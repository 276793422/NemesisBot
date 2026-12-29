//! 监督线程的行为测试：接管 / 拉起 / 丢失重拉 / 用户关闭 / 熔断 / 停机。
//!
//! 全部走假执行体 + 假桌宠（见 `testutil` 与 `test_support`），时序压到
//! 毫秒级。断言的是对外可观测的事实：阶段、拉起次数、预检次数、快照内容、
//! 假桌宠收到的命令行。B3 桥形态：监督线程对桌宠的一切查询 / 指令都走
//! host_bridge 静态槽（测试在 `Rig` 构造时装好假桥），旧的端口文件握手、
//! 监督者连接计数、广播退出事件均已退役——「外来端口占用」这类桥下不可
//! 能出现的形态不再有对应测试。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use super::test_support::{Behavior, Rig, fast_timing};
use super::*;
use crate::testutil::{FAKE_PET_VERSION, FakePet, wait_until};

/// 单个「等到某阶段」的上限（最慢的路径 = 三轮「等后继」+ 退避，远小于此）
const T: Duration = Duration::from_secs(5);

/// 等到运行中并返回快照
fn running(rig: &Rig) -> Snapshot {
    reaches(rig, Phase::Running);
    rig.rt.snapshot()
}

/// 等到指定阶段（失败时带上实际阶段）
fn reaches(rig: &Rig, want: Phase) {
    assert!(
        rig.wait_phase(want, T),
        "应在 {} 秒内进入「{}」，实际阶段：{}",
        T.as_secs(),
        want.label(),
        rig.rt.snapshot().phase.label()
    );
}

/// 等快照里的进程号变成 `pid`（失败时带上当前快照的阶段与进程号）
fn wait_pid(rig: &Rig, pid: u32) -> bool {
    wait_until(T, || rig.rt.snapshot().pid == Some(pid))
}

fn recent_texts(snap: &Snapshot) -> Vec<&str> {
    snap.recent.iter().map(|e| e.text.as_str()).collect()
}

/// 等最近动态里出现含 `needle` 的条目
fn wait_recent(rig: &Rig, needle: &str) {
    assert!(
        wait_until(T, || recent_texts(&rig.rt.snapshot())
            .iter()
            .any(|t| t.contains(needle))),
        "应在 {} 秒内看到含「{needle}」的最近动态，实际：{:?}",
        T.as_secs(),
        recent_texts(&rig.rt.snapshot())
    );
}

/// 离开作用域即停机的监督器（给「第二个监督器」用——断言失败也不留线程）
struct StopOnDrop(Runtime);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        let _ = self.0.stop();
    }
}

// ---------------------------------------------------------------------------
// 接管与拉起
// ---------------------------------------------------------------------------

#[test]
fn adopts_a_running_pet_without_launching() {
    let rig = Rig::new("adopt");
    let pet = FakePet::start(4242);
    rig.start();
    let snap = running(&rig);

    assert_eq!(rig.executor.launches(), 0, "已有桌宠在场时不应拉起");
    assert_eq!(rig.executor.prechecks(), 0, "已有桌宠在场时不需要预检");
    assert_eq!(snap.pid, Some(4242));
    assert_eq!(snap.managed, Some(true));
    assert_eq!(snap.pet_version.as_deref(), Some(FAKE_PET_VERSION));
    assert_eq!(snap.restarts, 0, "首次接管不算丢失后回来");
    assert_eq!(snap.last_error, None);
    assert!(
        snap.recent[0].text.starts_with("已接管桌宠"),
        "最近动态首行应是接管记录：{}",
        snap.recent[0].text
    );

    // 探测与接管后的首次状态轮询都落在假桌宠的命令记录里
    let commands = pet.commands();
    assert!(
        commands.iter().any(|c| c == protocol::STATE_LINE),
        "接管前后应至少查询过一次状态：{commands:?}"
    );

    // 稳定在位：不拉起、不反复接管（同 pid 的状态刷新不重复记账）
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(rig.rt.phase(), Phase::Running);
    assert_eq!(rig.executor.launches(), 0);
    assert_eq!(rig.rt.snapshot().recent.len(), 1, "在场期间不应新增动态");
}

#[test]
fn launches_when_no_pet_is_present() {
    let rig = Rig::new("launch");
    rig.start();
    let snap = running(&rig);

    assert_eq!(rig.executor.launches(), 1);
    assert_eq!(rig.executor.prechecks(), 1, "拉起前应做一次能力预检");
    assert_eq!(snap.pid, Some(5001));
    assert_eq!(snap.managed, Some(true));
    assert_eq!(snap.pet_version.as_deref(), Some(FAKE_PET_VERSION));
    assert_eq!(snap.restarts, 0);

    let commands = rig.executor.pets()[0].commands();
    assert!(
        commands.iter().any(|c| c == protocol::STATE_LINE),
        "拉起后应查询过状态：{commands:?}"
    );
    assert!(
        snap.recent[0].text.starts_with("已接管桌宠"),
        "{}",
        snap.recent[0].text
    );
}

// ---------------------------------------------------------------------------
// 用户关闭 / 接管 / 唤出
// ---------------------------------------------------------------------------

#[test]
fn user_quit_is_not_relaunched_until_asked() {
    let rig = Rig::new("user-quit");
    rig.start();
    running(&rig);
    let pet = rig.executor.pets()[0].clone();

    pet.exit_with(0);
    reaches(&rig, Phase::UserStopped);

    // 加密复查窗口（400ms）过去之后仍然不重拉
    assert!(
        !wait_until(Duration::from_millis(600), || rig.executor.launches() > 1),
        "用户关闭桌宠后不应自动重拉"
    );
    assert_eq!(rig.rt.phase(), Phase::UserStopped);
    let snap = rig.rt.snapshot();
    assert_eq!(snap.pid, None, "桌宠已不在场");
    assert_eq!(snap.last_error, None, "用户关闭不是错误");
    assert_eq!(snap.consecutive_failures, 0, "用户关闭不计失败");
    assert_eq!(
        recent_texts(&snap)[0],
        "用户关闭了桌宠——不自动重拉（面板「唤出」可再开）"
    );

    // 面板唤出：清零重来
    assert!(rig.rt.request_launch());
    let snap = running(&rig);
    assert_eq!(snap.pid, Some(5002), "唤出应拉起新的桌宠实例");
    assert_eq!(rig.executor.launches(), 2);
    assert_eq!(rig.executor.prechecks(), 2, "唤出应重新预检");
    assert_eq!(snap.restarts, 0, "唤出不是丢失后回来");
    let texts = recent_texts(&snap);
    assert!(texts[0].starts_with("已接管桌宠"), "{texts:?}");
    assert_eq!(texts[1], "面板请求唤出桌宠", "{texts:?}");
}

#[test]
fn takeover_by_another_pet_instance_is_followed_quickly() {
    let rig = Rig::new("takeover");
    rig.start();
    running(&rig);

    // 另一个桌宠实例接管了桥上的消费方槽位（用户自己双击 / 开机自启）：
    // 状态应答里的身份变了——在场状态下静默刷新，不算丢失重拉
    let successor = rig.executor.spawn_successor();
    assert!(
        wait_until(T, || {
            let snap = rig.rt.snapshot();
            snap.phase == Phase::Running && snap.pid == Some(successor.pid())
        }),
        "另一个实例接管后应及时跟上，实际：{}（pid {:?}）",
        rig.rt.snapshot().phase.label(),
        rig.rt.snapshot().pid
    );
    assert_eq!(rig.executor.launches(), 1, "接管别人的实例不应触发拉起");
    assert_eq!(rig.rt.snapshot().restarts, 0, "这不是丢失后回来");
}

#[test]
fn the_closed_pid_latch_filters_the_old_instance_until_a_new_one_appears() {
    let rig = Rig::new("latch");
    rig.start();
    running(&rig);
    let pid = rig.executor.pets()[0].pid();

    pet_exit_user_stop(&rig);
    // 旧实例垂死期间还在桥上应答（同一个进程号）：闩锁滤掉它，不重新接管
    let lingering = FakePet::start(pid);
    std::thread::sleep(Duration::from_millis(300));
    let snap = rig.rt.snapshot();
    assert_eq!(snap.phase, Phase::UserStopped, "垂死的桌宠不应被重新接管");
    assert_eq!(snap.pid, None);
    assert_eq!(snap.last_error, None, "不应被判成丢失");
    assert_eq!(snap.restarts, 0);
    assert_eq!(rig.executor.launches(), 1, "用户关闭桌宠后不应自动重拉");
    assert_eq!(
        recent_texts(&snap)
            .iter()
            .filter(|t| t.starts_with("用户关闭了桌宠"))
            .count(),
        1,
        "同一次关闭只记一条：{:?}",
        recent_texts(&snap)
    );

    // 新实例（不同进程号）出现：照常接管
    let fresh = rig.executor.spawn_successor();
    assert!(
        wait_until(T, || {
            let snap = rig.rt.snapshot();
            snap.phase == Phase::Running && snap.pid == Some(fresh.pid())
        }),
        "新实例应被照常接管，实际：{}（pid {:?}）",
        rig.rt.snapshot().phase.label(),
        rig.rt.snapshot().pid
    );
    assert_eq!(rig.executor.launches(), 1, "接管不拉起");
    let _ = lingering;
}

#[test]
fn another_pet_is_adopted_while_the_closed_one_lingers() {
    let rig = Rig::new("lingering-takeover");
    rig.start();
    running(&rig);
    let _old = rig.executor.pets()[0].clone();

    pet_exit_user_stop(&rig);
    // 用户自己重开：新实例接管桥上的消费方槽位（旧的这时才退场也来得及）
    let fresh = rig.executor.spawn_successor();
    assert!(
        wait_until(Duration::from_secs(1), || {
            let snap = rig.rt.snapshot();
            snap.phase == Phase::Running && snap.pid == Some(fresh.pid())
        }),
        "新实例应被照常接管，实际：{}（pid {:?}）",
        rig.rt.snapshot().phase.label(),
        rig.rt.snapshot().pid
    );
    assert_eq!(rig.executor.launches(), 1, "接管别人的实例不应触发拉起");

    // 旧实例这时候才真正退出：不影响已经接管的新实例
    std::thread::sleep(Duration::from_millis(300));
    let snap = rig.rt.snapshot();
    assert_eq!(snap.phase, Phase::Running);
    assert_eq!(snap.pid, Some(fresh.pid()));
    assert_eq!(rig.executor.launches(), 1);
    assert_eq!(snap.restarts, 0);
    assert_eq!(snap.last_error, None);
}

#[test]
fn launch_requests_never_cause_a_double_pet() {
    let rig = Rig::new("no-double-running");
    rig.start();
    let first = running(&rig).pid;
    for _ in 0..5 {
        assert!(rig.rt.request_launch());
    }
    for _ in 0..3 {
        assert!(rig.rt.kick());
    }
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(rig.rt.phase(), Phase::Running);
    assert_eq!(
        rig.rt.snapshot().pid,
        first,
        "在场时重复唤出应保持同一个实例"
    );
    assert_eq!(rig.executor.launches(), 1, "在场时重复唤出不应再拉");
    drop(rig);

    // 启动途中（等握手窗口里）连点唤出同理
    let rig = Rig::new("no-double-starting");
    rig.executor
        .set_behavior(Behavior::DieAfter(Duration::from_secs(30)));
    rig.start();
    assert!(wait_until(T, || rig.executor.launches() == 1));
    assert_eq!(rig.rt.phase(), Phase::Starting);
    for _ in 0..5 {
        let _ = rig.rt.request_launch();
    }
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(rig.executor.launches(), 1, "启动途中的唤出请求不应再拉一个");
    assert_eq!(rig.rt.phase(), Phase::Starting);
}

#[test]
fn recent_entries_are_capped_and_newest_first() {
    let rig = Rig::new("recent");
    rig.start();
    running(&rig);
    for _ in 0..5 {
        rig.executor.pets().last().expect("应有假桌宠").exit_with(0);
        reaches(&rig, Phase::UserStopped);
        assert!(rig.rt.request_launch());
        running(&rig);
    }
    let snap = rig.rt.snapshot();

    // 首次接管 + 5 轮 ×（关闭 / 唤出 / 接管）= 16 条，封顶 12
    assert_eq!(snap.recent.len(), RECENT_CAP, "最近动态应封顶");
    assert!(
        snap.recent[0].text.starts_with("已接管桌宠"),
        "{}",
        snap.recent[0].text
    );
    assert!(
        snap.recent.windows(2).all(|w| w[0].at >= w[1].at),
        "最新在前"
    );
    assert_eq!(
        recent_texts(&snap)
            .iter()
            .filter(|t| t.starts_with("已接管桌宠"))
            .count(),
        4,
        "封顶后应只留最近的记录"
    );
    assert_eq!(snap.restarts, 0, "用户关闭后唤出不算丢失重拉");
}

/// 让在场（本壳拉起）的假桌宠按「用户关闭」收场：退出码 0，等监督线程记账
fn pet_exit_user_stop(rig: &Rig) {
    rig.executor.pets().last().expect("应有假桌宠").exit_with(0);
    reaches(rig, Phase::UserStopped);
}

// ---------------------------------------------------------------------------
// 崩溃 / 丢失 / 熔断
// ---------------------------------------------------------------------------

#[test]
fn crash_is_relaunched_after_waiting_for_a_successor() {
    let rig = Rig::new("crash");
    rig.start();
    running(&rig);
    // 崩溃：退出码非 0，没有任何广播
    rig.executor.pets()[0].kill();

    reaches(&rig, Phase::Backoff);
    let snap = running(&rig);
    assert_eq!(snap.pid, Some(5002), "丢失后应重拉");
    assert_eq!(snap.restarts, 1);
    assert_eq!(snap.consecutive_failures, 1);
    assert_eq!(rig.executor.launches(), 2);
    assert_eq!(
        rig.executor.prechecks(),
        1,
        "执行体没变：重拉不应重跑能力预检"
    );
    assert_eq!(snap.last_error, None, "回来之后错误清掉");
    let texts = recent_texts(&snap);
    assert!(texts[0].starts_with("桌宠已回来"), "{texts:?}");
    assert!(
        texts
            .iter()
            .any(|t| t.starts_with("丢失桌宠：桌宠进程退出（退出码 1）")),
        "{texts:?}"
    );
}

#[test]
fn child_exit_waits_for_the_panic_restart_successor() {
    let rig = Rig::new("successor");
    // 执行体的 panic 兜底：子进程很快退出（没有桌宠），一会儿之后出现一
    // 个后继假桌宠
    rig.executor
        .set_behavior(Behavior::SuccessorAfter(Duration::from_millis(150)));
    rig.start();
    let snap = running(&rig);

    assert_eq!(snap.pid, Some(5002), "应接管执行体自己拉起的后继");
    assert_eq!(snap.restarts, 1);
    assert_eq!(
        rig.executor.launches(),
        1,
        "子进程退出 ≠ 桌宠死亡：不应抢跑重拉留下双实例"
    );
    assert!(
        snap.recent[0].text.starts_with("桌宠已回来"),
        "{}",
        snap.recent[0].text
    );
}

#[test]
fn three_early_failures_give_up_until_relaunched() {
    let rig = Rig::new("give-up");
    rig.executor
        .set_behavior(Behavior::DieAfter(Duration::from_millis(30)));
    rig.start();
    reaches(&rig, Phase::GaveUp);

    assert_eq!(rig.executor.launches(), 3, "熔断线是连续 3 次");
    let snap = rig.rt.snapshot();
    assert_eq!(snap.consecutive_failures, 3);
    assert!(
        snap.last_error
            .as_deref()
            .unwrap_or("")
            .contains("启动后即退出"),
        "应记下最后一次失败的原因：{:?}",
        snap.last_error
    );
    assert!(
        snap.recent[0]
            .text
            .starts_with("连续 3 次拉起失败，已停止自动重拉"),
        "{}",
        snap.recent[0].text
    );

    // 熔断之后不再拉起
    assert!(
        !wait_until(Duration::from_millis(400), || rig.executor.launches() > 3),
        "熔断后不应继续拉起"
    );
    assert_eq!(rig.rt.phase(), Phase::GaveUp);

    // 故障过去之后人点唤出：清零重来，并且不空等一个「等后继」窗口
    rig.executor.set_behavior(Behavior::Pet);
    assert!(rig.rt.request_launch());
    let snap = running(&rig);
    assert_eq!(snap.pid, Some(5004));
    assert_eq!(rig.executor.launches(), 4);
    assert_eq!(snap.consecutive_failures, 0);
    assert_eq!(snap.last_error, None);
}

// ---------------------------------------------------------------------------
// 反连链路断开（进程还在 / 进程退出 / 接管形态）
// ---------------------------------------------------------------------------

#[test]
fn a_link_loss_while_connected_is_watched_not_doubled() {
    let rig = Rig::new("link-watch");
    rig.start();
    running(&rig);
    let pet = rig.executor.pets()[0].clone();

    // 反连链路断了（进程还在）：转入链路观察，不判丢失
    pet.set_link_down(true);
    wait_recent(&rig, "桌宠反连链路已断开（consumer connection lost）");
    assert!(recent_texts(&rig.rt.snapshot())[0].contains("进程还在，观察退出或链路恢复"));

    // 链路恢复：虚惊一场，原样继续看管
    pet.set_link_down(false);
    wait_recent(&rig, "桌宠反连链路已恢复");
    let snap = running(&rig);
    assert_eq!(snap.pid, Some(5001));
    assert_eq!(rig.executor.launches(), 1, "虚惊一场不该拉第二个实例");
    assert_eq!(snap.restarts, 0, "链路恢复不算丢失后回来");
}

#[test]
fn a_dirty_exit_during_link_watch_relaunches() {
    let rig = Rig::new("link-watch-dirty");
    rig.start();
    running(&rig);
    let pet = rig.executor.pets()[0].clone();

    pet.set_link_down(true);
    wait_recent(&rig, "桌宠反连链路已断开");
    // 链路断开期间进程非 0 退出：崩溃类，重拉（退出由监督线程按拍观察，
    // 轮到它之前阶段仍是运行中——先等新实例的 pid 再取快照）
    pet.kill();
    assert!(
        wait_pid(&rig, 5002),
        "崩溃后应重拉，实际：{}",
        rig.rt.snapshot().phase.label()
    );
    let snap = running(&rig);
    assert_eq!(snap.pid, Some(5002), "崩溃后应重拉");
    assert_eq!(snap.restarts, 1);
    assert_eq!(rig.executor.launches(), 2);
    assert!(
        recent_texts(&snap)
            .iter()
            .any(|t| t.contains("桌宠进程已退出（退出码 1）——反连链路此前已断开")),
        "{:?}",
        recent_texts(&snap)
    );
}

#[test]
fn a_clean_exit_during_link_watch_is_user_stop() {
    let rig = Rig::new("link-watch-clean");
    rig.start();
    running(&rig);
    let pet = rig.executor.pets()[0].clone();

    pet.set_link_down(true);
    wait_recent(&rig, "桌宠反连链路已断开");
    // 链路断开期间进程干净退出：分不清是不是用户点的关闭——按用户关闭
    // 记账不重拉（此时重拉多半撞上还没恢复的链路）
    pet.exit_with(0);
    reaches(&rig, Phase::UserStopped);
    assert!(
        !wait_until(Duration::from_millis(600), || rig.executor.launches() > 1),
        "链路断开期间的干净退出不应自动重拉"
    );
    assert!(
        recent_texts(&rig.rt.snapshot())[0].starts_with("用户关闭了桌宠"),
        "{:?}",
        recent_texts(&rig.rt.snapshot())
    );
}

#[test]
fn an_adopted_pets_link_loss_is_recorded_conservatively() {
    let rig = Rig::new("adopted-link-lost");
    let pet = FakePet::start(4242);
    rig.start();
    running(&rig);

    // 接管形态（无子进程句柄）：链路断开无法按退出码分类——保守按用户
    // 关闭记账，不设闩锁，链路恢复探测照常接管
    pet.set_link_down(true);
    reaches(&rig, Phase::UserStopped);
    assert_eq!(rig.executor.launches(), 0, "链路断开不该拉起");
    assert!(
        recent_texts(&rig.rt.snapshot())[0]
            .contains("无法确认桌宠退出，按用户关闭记账——不自动重拉"),
        "{:?}",
        recent_texts(&rig.rt.snapshot())
    );

    // 链路恢复：同一只桌宠照常接管（没有闩锁）
    pet.set_link_down(false);
    assert!(
        wait_until(T, || {
            let snap = rig.rt.snapshot();
            snap.phase == Phase::Running && snap.pid == Some(4242)
        }),
        "链路恢复后应重新接管，实际：{}（pid {:?}）",
        rig.rt.snapshot().phase.label(),
        rig.rt.snapshot().pid
    );
    assert_eq!(rig.executor.launches(), 0);
    assert_eq!(rig.rt.snapshot().restarts, 0, "保守记账不算丢失重拉");
}

// ---------------------------------------------------------------------------
// quit 在途观察窗（工具面发 quit 之后监督线程的记账）
// ---------------------------------------------------------------------------

#[test]
fn quit_inflight_window_clean_exit_is_user_stop() {
    let rig = Rig::new("quit-inflight-clean");
    rig.start();
    running(&rig);
    let pet = rig.executor.pets()[0].clone();

    assert!(rig.rt.notify_quit_inflight(), "在途窗口应受理");
    pet.exit_with(0);
    reaches(&rig, Phase::UserStopped);
    assert_eq!(rig.executor.launches(), 1);
}

#[test]
fn quit_inflight_window_dirty_exit_is_also_user_stop() {
    let rig = Rig::new("quit-inflight-dirty");
    rig.start();
    running(&rig);
    let pet = rig.executor.pets()[0].clone();

    assert!(rig.rt.notify_quit_inflight(), "在途窗口应受理");
    // 指令是我们发的：窗口内即便退出码非 0，也按用户关闭记账
    pet.kill();
    reaches(&rig, Phase::UserStopped);
    assert_eq!(rig.executor.launches(), 1);
    assert!(
        !recent_texts(&rig.rt.snapshot())
            .iter()
            .any(|t| t.starts_with("丢失桌宠")),
        "窗口内的退出不该判丢失：{:?}",
        recent_texts(&rig.rt.snapshot())
    );
}

#[test]
fn quit_window_expiry_restores_normal_watch() {
    let rig = Rig::new("quit-inflight-expiry");
    rig.start();
    running(&rig);
    let pet = rig.executor.pets()[0].clone();

    assert!(rig.rt.notify_quit_inflight(), "在途窗口应受理");
    // 窗口 = quit_kill_wait(250ms) + user_stop_watch(400ms)；窗口从监督线程
    // 读到通知那一拍起算（至多晚一个 event_tick），留足余量等它过去
    std::thread::sleep(Duration::from_millis(900));
    pet.kill();
    assert!(
        wait_pid(&rig, 5002),
        "窗口过期后的崩溃照常重拉，实际：{}",
        rig.rt.snapshot().phase.label()
    );
    let snap = running(&rig);
    assert_eq!(snap.pid, Some(5002), "窗口过期后的崩溃照常重拉");
    assert_eq!(snap.restarts, 1);
    assert_eq!(rig.executor.launches(), 2);
}

// ---------------------------------------------------------------------------
// 应答形态对不上（应答不是 JSON = 链路面问题，不是崩溃）
// ---------------------------------------------------------------------------

#[test]
fn a_garbage_state_reply_is_a_link_loss_not_a_crash() {
    let rig = Rig::new("garbage-reply");
    rig.start();
    running(&rig);
    let pet = rig.executor.pets()[0].clone();

    pet.set_state_line(Some("bogus"));
    wait_recent(&rig, "桌宠反连链路已断开");
    assert!(
        recent_texts(&rig.rt.snapshot())[0].contains("应答不是 JSON"),
        "{:?}",
        recent_texts(&rig.rt.snapshot())
    );

    pet.set_state_line(None);
    wait_recent(&rig, "桌宠反连链路已恢复");
    assert_eq!(rig.executor.launches(), 1);
}

// ---------------------------------------------------------------------------
// 挂起态（锁屏 / 睡眠）
// ---------------------------------------------------------------------------

#[test]
fn suspended_pet_is_adopted_and_recovers_when_it_wakes() {
    let rig = Rig::new("suspended");
    let pet = FakePet::start(4242);
    // 锁屏 / 睡眠：桥上在场，引擎不应答
    pet.set_suspended(true);
    rig.start();
    let snap = running(&rig);

    assert_eq!(snap.pid, None, "挂起态读不到进程号");
    assert!(
        snap.recent[0].text.contains("不应答"),
        "{}",
        snap.recent[0].text
    );
    assert_eq!(rig.executor.launches(), 0, "挂起的桌宠在场，不应再拉一个");

    pet.set_suspended(false);
    assert!(wait_pid(&rig, 4242), "醒来后应读到进程号");
    let snap = rig.rt.snapshot();
    assert_eq!(snap.managed, Some(true));
    assert!(
        snap.recent[0].text.starts_with("桌宠恢复应答"),
        "{}",
        snap.recent[0].text
    );
    assert_eq!(rig.executor.launches(), 0);
    assert_eq!(snap.restarts, 0, "挂起醒来不算丢失后回来");
}

// ---------------------------------------------------------------------------
// 执行体缺席 / 不兼容 / 无桌面
// ---------------------------------------------------------------------------

#[test]
fn missing_executor_is_reported_and_recovers_when_it_appears() {
    let rig = Rig::new("missing");
    let exe = rig.executor.exe_path();
    rig.executor.set_exe(None);
    rig.start();
    reaches(&rig, Phase::ExecutorMissing);

    assert_eq!(rig.executor.launches(), 0);
    let snap = rig.rt.snapshot();
    assert_eq!(snap.last_error.as_deref(), Some("测试注入：执行体缺席"));
    assert_eq!(
        recent_texts(&snap)[0],
        "找不到桌宠执行体：测试注入：执行体缺席"
    );

    // 阶段不变时不刷屏
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(
        recent_texts(&rig.rt.snapshot())
            .iter()
            .filter(|t| t.starts_with("找不到桌宠执行体"))
            .count(),
        1
    );

    rig.executor.set_exe(Some(exe));
    let snap = running(&rig);
    assert_eq!(snap.pid, Some(5001), "执行体出现后自动拉起");
    assert_eq!(snap.last_error, None);
}

#[test]
fn incompatible_executor_is_rechecked_on_relaunch() {
    let rig = Rig::new("incompatible");
    rig.executor
        .set_precheck(Precheck::Incompatible("测试注入：版本太旧".into()));
    rig.start();
    reaches(&rig, Phase::ExecutorIncompatible);

    assert_eq!(
        rig.executor.launches(),
        0,
        "不支持托管形态的执行体不应被拉起"
    );
    assert_eq!(rig.executor.prechecks(), 1);
    let snap = rig.rt.snapshot();
    assert_eq!(snap.last_error.as_deref(), Some("测试注入：版本太旧"));
    assert_eq!(
        recent_texts(&snap)[0],
        "桌宠执行体不可用：测试注入：版本太旧"
    );

    // 换成了兼容的执行体：不自动重试（人点唤出才重新预检）
    rig.executor.set_precheck(Precheck::Capable);
    assert!(
        !wait_until(Duration::from_millis(400), || rig.executor.prechecks() > 1),
        "执行体不兼容阶段不应自动重试"
    );
    assert_eq!(rig.rt.phase(), Phase::ExecutorIncompatible);

    assert!(rig.rt.request_launch());
    let snap = running(&rig);
    assert_eq!(rig.executor.prechecks(), 2, "唤出应作废预检缓存、重新预检");
    assert_eq!(snap.pid, Some(5001));
    assert_eq!(rig.executor.launches(), 1);
    assert_eq!(snap.last_error, None);
}

#[test]
fn no_interactive_session_means_unavailable_until_one_appears() {
    let interactive = Arc::new(AtomicBool::new(false));
    let probe = {
        let interactive = Arc::clone(&interactive);
        move || Some(interactive.load(Ordering::Relaxed))
    };
    let rig = Rig::with_timing_and_probe("unavailable", fast_timing(), probe);
    rig.start();
    reaches(&rig, Phase::Unavailable);

    assert_eq!(rig.executor.launches(), 0, "没有可交互桌面时不拉起");
    assert_eq!(rig.rt.snapshot().last_error, None, "没有桌面不是错误");
    assert_eq!(
        recent_texts(&rig.rt.snapshot())[0],
        "当前登录会话没有可交互桌面——桌宠不可用"
    );

    interactive.store(true, Ordering::Relaxed);
    let snap = running(&rig);
    assert_eq!(snap.pid, Some(5001), "有了可交互桌面后自动拉起");
}

// ---------------------------------------------------------------------------
// 待机（auto_start 关：默认不拉起）
// ---------------------------------------------------------------------------

#[test]
fn standby_does_not_launch_until_asked() {
    let rig = Rig::new("standby");
    rig.start_standby();

    assert!(rig.wait_phase(Phase::Standby, T), "应进入待机");
    // 稳定在待机：不碰执行体（不定位 / 不预检 / 不拉起）
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(rig.rt.phase(), Phase::Standby);
    assert_eq!(rig.executor.launches(), 0, "待机不应拉起");
    assert_eq!(rig.executor.prechecks(), 0, "待机不应预检");
    let snap = rig.rt.snapshot();
    assert_eq!(snap.pid, None);
    assert_eq!(snap.last_error, None, "待机不是错误");
    assert_eq!(snap.consecutive_failures, 0);

    // 面板唤出：从头拉起
    assert!(rig.rt.request_launch());
    let snap = running(&rig);
    assert_eq!(snap.pid, Some(5001));
    assert_eq!(rig.executor.launches(), 1);
    assert_eq!(rig.executor.prechecks(), 1);
    assert_eq!(snap.restarts, 0);
    let texts = recent_texts(&snap);
    assert!(texts[0].starts_with("已接管桌宠"), "{texts:?}");
    assert_eq!(texts[1], "面板请求唤出桌宠", "{texts:?}");
}

#[test]
fn standby_adopts_an_independently_launched_pet() {
    // 用户自己双击了桌宠（独立形态在场）：待机照常接管，只是不主动拉起
    let rig = Rig::new("standby-adopt");
    let pet = FakePet::start(4242);
    rig.start_standby();

    let snap = running(&rig);
    assert_eq!(snap.pid, Some(4242));
    assert_eq!(rig.executor.launches(), 0, "接管不拉起");
    assert_eq!(rig.executor.prechecks(), 0);
    let texts = recent_texts(&snap);
    assert!(
        texts[0].starts_with("已接管桌宠"),
        "待机接管应照常记账：{texts:?}"
    );

    // 用户关掉它：记「用户关闭」，不回待机也不拉起（auto_start 只管
    // 网关启动那一拍，之后的去留归用户）
    pet.exit_with(0);
    reaches(&rig, Phase::UserStopped);
    assert!(
        !wait_until(Duration::from_millis(600), || rig.executor.launches() > 0),
        "待机接管过的桌宠被关闭后也不应自动拉起"
    );
}

#[test]
fn unavailable_during_standby_returns_to_standby_without_launching() {
    let interactive = Arc::new(AtomicBool::new(false));
    let probe = {
        let interactive = Arc::clone(&interactive);
        move || Some(interactive.load(Ordering::Relaxed))
    };
    let rig = Rig::with_timing_and_probe("standby-unavailable", fast_timing(), probe);
    rig.start_standby();
    reaches(&rig, Phase::Unavailable);
    assert_eq!(rig.executor.launches(), 0);

    // 桌面恢复：回待机（不是启动中——待机的「不拉起」意图要保留）
    interactive.store(true, Ordering::Relaxed);
    assert!(
        rig.wait_phase(Phase::Standby, T),
        "恢复后应回待机，实际：{}",
        rig.rt.snapshot().phase.label()
    );
    // 稳定回待机：不拉起
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(rig.rt.phase(), Phase::Standby);
    assert_eq!(rig.executor.launches(), 0);
    assert_eq!(rig.executor.prechecks(), 0);

    // 面板唤出照常能拉起
    assert!(rig.rt.request_launch());
    let snap = running(&rig);
    assert_eq!(snap.pid, Some(5001));
}

// ---------------------------------------------------------------------------
// 启动幂等 / 停机 / 多监督器
// ---------------------------------------------------------------------------

#[test]
fn start_is_idempotent_and_kick_rereads_state() {
    // 状态轮询间隔拉到很长：状态请求只可能来自「踢一脚」
    let timing = Timing {
        state_poll_interval: Duration::from_secs(600),
        ..fast_timing()
    };
    let rig = Rig::with_timing("idempotent", timing);
    rig.start();
    running(&rig);
    let pet = rig.executor.pets()[0].clone();

    assert!(
        rig.rt.start(rig.executor.clone(), true),
        "已在跑：第二次启动应无副作用地成功"
    );
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(rig.executor.launches(), 1);
    assert_eq!(rig.rt.phase(), Phase::Running);

    let before = pet.commands().len();
    assert!(
        !wait_until(Duration::from_millis(300), || pet.commands().len() > before),
        "轮询间隔很长：没有踢一脚就不该有状态请求"
    );
    assert!(rig.rt.kick());
    assert!(
        wait_until(T, || pet.commands().len() > before),
        "踢一脚应立刻重读一次状态"
    );
}

#[test]
fn stop_disconnects_without_quit() {
    let rig = Rig::new("stop");
    rig.start();
    running(&rig);
    let pet = rig.executor.pets()[0].clone();
    let base = pet.commands().len();

    assert!(rig.rt.stop(), "停机应在一轮等待内完成");
    assert_eq!(rig.rt.phase(), Phase::Stopped);
    let snap = rig.rt.snapshot();
    assert_eq!(snap.pid, None);
    assert_eq!(snap.last_error, None, "停机不是错误");
    assert!(
        recent_texts(&snap)[0].contains("桌宠插件已停机（桌宠本身保持原样）"),
        "{:?}",
        recent_texts(&snap)
    );

    // 停机只断开（不再查询），不应发 quit
    assert!(
        !pet.commands()[base..].iter().any(|c| c.contains("quit")),
        "停机不应发 quit：{:?}",
        &pet.commands()[base..]
    );

    // 再次启动：原样接管同一个桌宠（不拉新的）
    assert!(rig.rt.start(rig.executor.clone(), true));
    let snap = running(&rig);
    assert_eq!(snap.pid, Some(5001));
    assert_eq!(rig.executor.launches(), 1);
    assert_eq!(snap.restarts, 0, "停机后再启动不算丢失后回来");
}

#[test]
fn stop_completes_while_waiting_for_the_pet_to_come_up() {
    // 子进程不退出、桥上也没有桌宠：停在「等上线握手」里（握手窗口拉长
    // 到盖住整个用例，避免撞上握手超时转退避的抖动）
    let timing = Timing {
        handshake_wait: Duration::from_secs(30),
        ..fast_timing()
    };
    let rig = Rig::with_timing("stop-starting", timing);
    rig.executor
        .set_behavior(Behavior::DieAfter(Duration::from_secs(60)));
    rig.start();
    assert!(wait_until(T, || rig.executor.launches() == 1));
    assert_eq!(rig.rt.phase(), Phase::Starting);

    assert!(rig.rt.stop(), "启动途中停机也应在一轮等待内完成");
    assert_eq!(rig.rt.phase(), Phase::Stopped);
}

#[test]
fn two_runtimes_adopt_the_same_pet() {
    // 两个网关（或网关重启后的新旧监督线程交叠）指向同一个桥：都只接管、
    // 谁也不拉起；一方停机不影响另一方
    let rig = Rig::new("two-supervisors");
    FakePet::start(4242);
    let other = StopOnDrop(Runtime::with_session_probe(fast_timing(), || Some(true)));
    assert!(other.0.start(rig.executor.clone(), true));
    assert!(wait_until(T, || other.0.phase() == Phase::Running));
    rig.start();

    let snap = running(&rig);
    assert_eq!(snap.pid, Some(4242));
    assert_eq!(other.0.snapshot().pid, Some(4242));
    assert_eq!(
        rig.executor.launches(),
        0,
        "已有桌宠在场：两个监督器都不拉起"
    );

    // 一方停机：另一方照常在位，谁也不拉起
    assert!(other.0.stop(), "一方停机");
    assert!(other.0.snapshot().recent[0].text.contains("桌宠插件已停机"));
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(rig.rt.phase(), Phase::Running, "另一方照常在位");
    assert_eq!(rig.rt.snapshot().pid, Some(4242));
    assert_eq!(rig.executor.launches(), 0, "一方停机后另一方不应抢着拉起");
    assert!(
        !wait_until(Duration::from_millis(200), || rig.executor.launches() > 0),
        "一方停机后另一方不应抢着拉起"
    );
}

// ---------------------------------------------------------------------------
// 对外快照
// ---------------------------------------------------------------------------

#[test]
fn snapshot_json_is_flat_and_complete() {
    let stopped = Snapshot::stopped().to_json(true);
    let mut keys: Vec<String> = stopped
        .as_object()
        .expect("快照应是 JSON 对象")
        .keys()
        .cloned()
        .collect();
    keys.sort();
    let mut want: Vec<String> = [
        "phase",
        "phase_label",
        "pid",
        "managed",
        "pet_version",
        "restarts",
        "consecutive_failures",
        "last_error",
        "recent",
        "frozen",
    ]
    .iter()
    .map(|k| k.to_string())
    .collect();
    want.sort();
    assert_eq!(keys, want, "np_status 载荷的键集应稳定");
    assert_eq!(stopped["phase"], "stopped");
    assert_eq!(stopped["phase_label"], "插件已停机");
    assert_eq!(stopped["frozen"], true);
    assert_eq!(stopped["recent"], serde_json::json!([]));

    let rig = Rig::new("json");
    rig.start();
    let live = running(&rig).to_json(false);
    assert_eq!(live["phase"], "running");
    assert_eq!(live["phase_label"], "运行中");
    assert_eq!(live["pid"], 5001);
    assert_eq!(live["managed"], true);
    assert_eq!(live["pet_version"], FAKE_PET_VERSION);
    assert_eq!(live["restarts"], 0);
    assert_eq!(live["consecutive_failures"], 0);
    assert_eq!(live["last_error"], serde_json::Value::Null);
    assert_eq!(live["frozen"], false);
    assert!(live["recent"].is_array() && !live["recent"].as_array().unwrap().is_empty());
    assert!(live["recent"][0]["text"].is_string());
    assert!(live["recent"][0]["age_secs"].is_u64());
}

#[test]
fn stop_timeout_then_start_replaces_the_draining_supervisor() {
    // BUG-20261230-005：监督线程卡在慢宿主回调里时 stop 的有界收尾超时，
    // Stop 已入队。此前 start 对这个僵尸发 Kick 就答「已在跑」——Kick 排在
    // Stop 之后会被吞，僵尸退场把 stopped 发布出来，np_start 的「成功」成了
    // 假话，工具面全部拒答，插件无声死亡。现在走接续重启：join 旧线程后
    // 起新循环，最终回到 Running。
    let rig = Rig::with_timing("runtime-zombie-start", fast_timing());
    rig.start();
    reaches(&rig, Phase::Running);
    let pet = Arc::clone(rig.executor.pets().last().expect("应有假桌宠"));
    pet.set_hub_delay(Duration::from_secs(3));
    rig.rt.kick();
    // 等监督线程进入慢回调（event_tick 一拍 + 余量；回调 3 秒 > stop_wait 2 秒，
    // 剩余回调时长必然吃满 reap 窗口）
    std::thread::sleep(Duration::from_millis(500));
    assert!(!rig.rt.stop(), "慢回调内 stop 的有界收尾应超时");
    assert!(rig.rt.start(rig.executor.clone(), true), "接续重启应成功");
    assert!(
        rig.wait_phase(Phase::Running, Duration::from_secs(15)),
        "接续线程应接住旧桌宠回到 Running，实际 {:?}",
        rig.rt.phase()
    );
    assert_eq!(rig.executor.launches(), 1, "接管旧桌宠，不该新拉起");
    pet.set_hub_delay(Duration::ZERO);
    assert!(rig.rt.stop(), "撤掉慢桥后停机应有界退出");
}
