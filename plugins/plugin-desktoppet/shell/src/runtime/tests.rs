//! 监督线程的行为测试：接管 / 拉起 / 丢失重拉 / 用户关闭 / 熔断 / 停机。
//!
//! 全部走假执行体 + 假桌宠（见 `testutil` 与 `test_support`），时序压到
//! 毫秒级。断言的是对外可观测的事实：阶段、拉起次数、预检次数、快照内容、
//! 假桌宠收到的命令行与在线连接数。

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use super::test_support::{Behavior, Rig, fast_timing};
use super::*;
use crate::testutil::{FAKE_PET_VERSION, FakePet, Greeting, wait_until};

/// 单个「等到某阶段」的上限（最慢的路径 = 三轮「等后继」+ 退避，远小于此）
const T: Duration = Duration::from_secs(5);

const SUPERVISOR_HELLO: &str = r#"{"hello":"supervisor"}"#;
const PROBE_HELLO: &str = r#"{"action":"hello"}"#;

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

fn count(lines: &[String], line: &str) -> usize {
    lines.iter().filter(|l| l.as_str() == line).count()
}

fn recent_texts(snap: &Snapshot) -> Vec<&str> {
    snap.recent.iter().map(|e| e.text.as_str()).collect()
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
    let pet = rig.executor.track(FakePet::start(&rig.port_file, 4242));
    rig.start();
    let snap = running(&rig);

    assert_eq!(rig.executor.launches(), 0, "已有桌宠在场时不应拉起");
    assert_eq!(rig.executor.prechecks(), 0, "已有桌宠在场时不需要预检");
    assert_eq!(snap.pid, Some(4242));
    assert_eq!(snap.managed, Some(true));
    assert_eq!(snap.pet_version.as_deref(), Some(FAKE_PET_VERSION));
    assert_eq!(
        snap.port,
        protocol::read_port(&rig.port_file),
        "监听端口取自端口文件"
    );
    assert_eq!(snap.restarts, 0, "首次接管不算丢失后回来");
    assert_eq!(snap.last_error, None);
    assert!(
        snap.recent[0].text.starts_with("已接管桌宠"),
        "最近动态首行应是接管记录：{}",
        snap.recent[0].text
    );

    let commands = pet.commands();
    assert!(
        commands.iter().any(|c| c == SUPERVISOR_HELLO),
        "应以监督者身份握手：{commands:?}"
    );
    assert!(
        commands.iter().any(|c| c == protocol::STATE_LINE),
        "握手后应读一次状态：{commands:?}"
    );

    // 稳定在位：不拉起、不反复握手
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(rig.rt.phase(), Phase::Running);
    assert_eq!(rig.executor.launches(), 0);
    assert_eq!(
        count(&pet.commands(), SUPERVISOR_HELLO),
        1,
        "只应有一条监督者连接"
    );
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
    assert_eq!(commands[0], PROBE_HELLO, "拉起后第一个连接应是探测握手");
    assert_eq!(
        count(&commands, SUPERVISOR_HELLO),
        1,
        "只应有一条监督者连接"
    );
    assert!(
        snap.recent[0].text.starts_with("已接管桌宠"),
        "{}",
        snap.recent[0].text
    );
}

#[test]
fn foreign_port_file_is_not_adopted() {
    let rig = Rig::new("foreign");
    // 端口文件还在，但端口已被别的行协议程序复用（握手签名对不上）
    let foreign = rig
        .executor
        .track(FakePet::start_with(&rig.port_file, 9999, Greeting::Foreign));
    rig.start();
    let snap = running(&rig);

    assert_eq!(snap.pid, Some(5001), "端口文件指向的不是桌宠：应拉起新实例");
    assert_eq!(rig.executor.launches(), 1);
    assert_eq!(snap.restarts, 0);

    let commands = foreign.commands();
    assert!(
        commands.iter().any(|c| c == PROBE_HELLO),
        "应先探测过旧端口"
    );
    assert!(
        !commands.iter().any(|c| c == SUPERVISOR_HELLO),
        "对面不是桌宠，不应认监督者身份：{commands:?}"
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

    pet.broadcast_quit(None);
    pet.kill();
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
    let old = rig.executor.pets()[0].clone();

    // 另一个桌宠实例启动（用户自己双击 / 开机自启）：它先写新端口文件，
    // 再请旧实例退出——旧实例广播的 quit 不带 reason
    rig.executor.track(FakePet::start(&rig.port_file, 6001));
    old.broadcast_quit(None);
    old.kill();

    // 生产时序下加密复查窗口 3 秒 / 步长 500ms；慢轮询是 5 秒一拍——
    // 这里用测试时序的等价窗口（400ms）内跟上
    assert!(
        wait_until(Duration::from_millis(600), || {
            let snap = rig.rt.snapshot();
            snap.phase == Phase::Running && snap.pid == Some(6001)
        }),
        "另一个实例接管后应及时跟上，实际：{}（pid {:?}）",
        rig.rt.snapshot().phase.label(),
        rig.rt.snapshot().pid
    );
    assert_eq!(rig.executor.launches(), 1, "接管别人的实例不应触发拉起");
    assert_eq!(rig.rt.snapshot().restarts, 0, "这不是丢失后回来");
}

#[test]
fn a_pet_that_lingers_after_user_quit_is_not_adopted_again() {
    let rig = Rig::new("lingering-quit");
    rig.start();
    running(&rig);
    let pet = rig.executor.pets()[0].clone();

    // 用户关闭：桌宠先把退出事件广播出去，清理现场要一会儿——这段时间里
    // 它还在监听，握手和状态查询都照常应答
    pet.broadcast_quit(None);
    reaches(&rig, Phase::UserStopped);

    // 加密复查窗口（400ms）过去之后仍按「用户关闭」处理
    std::thread::sleep(Duration::from_millis(700));
    let snap = rig.rt.snapshot();
    assert_eq!(snap.phase, Phase::UserStopped, "垂死的桌宠不应被重新接管");
    assert_eq!(snap.pid, None);
    assert_eq!(snap.last_error, None, "不应被判成丢失");
    assert_eq!(snap.restarts, 0);
    assert_eq!(rig.executor.launches(), 1, "用户关闭桌宠后不应自动重拉");
    assert_eq!(
        count(&pet.commands(), SUPERVISOR_HELLO),
        1,
        "不应重新连上垂死的桌宠认监督者身份：{:?}",
        pet.commands()
    );
    assert_eq!(
        recent_texts(&snap)
            .iter()
            .filter(|t| t.starts_with("用户关闭了桌宠"))
            .count(),
        1,
        "同一次关闭只记一条：{:?}",
        recent_texts(&snap)
    );

    // 它真正退出之后仍是「用户关闭」；面板唤出才拉新的
    pet.kill();
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(rig.rt.phase(), Phase::UserStopped);
    assert_eq!(rig.executor.launches(), 1);
    assert!(rig.rt.request_launch());
    let snap = running(&rig);
    assert_eq!(snap.pid, Some(5002));
    assert_eq!(rig.executor.launches(), 2);
}

#[test]
fn another_pet_is_adopted_while_the_closed_one_lingers() {
    let rig = Rig::new("lingering-takeover");
    rig.start();
    running(&rig);
    let old = rig.executor.pets()[0].clone();

    old.broadcast_quit(None);
    reaches(&rig, Phase::UserStopped);
    // 用户自己重开：新实例写新端口文件（旧的这时才退场也来得及）
    rig.executor.track(FakePet::start(&rig.port_file, 6001));
    assert!(
        wait_until(Duration::from_secs(1), || {
            let snap = rig.rt.snapshot();
            snap.phase == Phase::Running && snap.pid == Some(6001)
        }),
        "新实例应被照常接管，实际：{}（pid {:?}）",
        rig.rt.snapshot().phase.label(),
        rig.rt.snapshot().pid
    );
    assert_eq!(rig.executor.launches(), 1, "接管别人的实例不应触发拉起");

    // 旧实例这时候才真正退出：不影响已经接管的新实例
    old.kill();
    std::thread::sleep(Duration::from_millis(300));
    let snap = rig.rt.snapshot();
    assert_eq!(snap.phase, Phase::Running);
    assert_eq!(snap.pid, Some(6001));
    assert_eq!(rig.executor.launches(), 1);
    assert_eq!(snap.restarts, 0);
    assert_eq!(snap.last_error, None);
}

#[test]
fn launch_while_the_closed_pet_lingers_adopts_the_new_instance() {
    let rig = Rig::new("lingering-launch");
    rig.start();
    running(&rig);
    let old = rig.executor.pets()[0].clone();

    old.broadcast_quit(None);
    reaches(&rig, Phase::UserStopped);
    // 用户马上点了「唤出」
    assert!(rig.rt.request_launch());
    let snap = running(&rig);
    assert_eq!(snap.pid, Some(5002), "唤出应拉起新的实例并接管它");
    assert_eq!(rig.executor.launches(), 2);
    assert_eq!(snap.restarts, 0);
    assert_eq!(snap.last_error, None);
    assert_eq!(
        count(&old.commands(), SUPERVISOR_HELLO),
        1,
        "不应连到垂死的旧实例上认监督者身份"
    );
}

#[test]
fn closed_pet_guard_is_lifted_once_the_pet_is_really_gone() {
    let rig = Rig::new("guard-lift");
    let old = rig.executor.track(FakePet::start(&rig.port_file, 4242));
    // 关闭前正挂着（锁屏）：壳只认识它的端口，读不到进程号
    old.set_suspended(true);
    rig.start();
    let snap = running(&rig);
    assert_eq!(snap.pid, None);
    let port = snap.port.expect("监听端口已知");

    // 用户关闭；垂死期间引擎不应答——探测看到的是挂起态，同样不能重新接管
    old.broadcast_quit(None);
    reaches(&rig, Phase::UserStopped);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        rig.rt.phase(),
        Phase::UserStopped,
        "垂死期间不应按挂起态重新接管"
    );
    assert_eq!(rig.executor.launches(), 0);
    assert_eq!(count(&old.commands(), SUPERVISOR_HELLO), 1);

    // 它真的走了之后，同一个端口上出现另一只桌宠（端口被系统复用）：
    // 闸只认已关闭的那一只，新的照常接管
    old.kill();
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(rig.rt.phase(), Phase::UserStopped);
    let fresh = rig
        .executor
        .track(FakePet::start_on(&rig.port_file, 4343, port));
    assert!(
        wait_until(T, || {
            let snap = rig.rt.snapshot();
            snap.phase == Phase::Running && snap.pid == Some(4343)
        }),
        "旧桌宠确已离场后，同端口的新桌宠应被接管，实际：{}（pid {:?}）",
        rig.rt.snapshot().phase.label(),
        rig.rt.snapshot().pid
    );
    assert_eq!(rig.executor.launches(), 0, "接管不拉起");
    assert_eq!(
        count(&fresh.commands(), SUPERVISOR_HELLO),
        1,
        "应以监督者身份接管新桌宠"
    );
}

#[test]
fn closed_pet_is_recognized_by_port_and_pid() {
    let info = |port: u16, pid: u32| {
        Probe::Alive(PetInfo {
            port,
            pid,
            managed: true,
            version: String::new(),
        })
    };
    let closed = ClosedPet {
        pid: Some(4242),
        port: 5100,
    };
    assert!(closed.matches(&info(5100, 4242)), "同一个端口同一只");
    assert!(
        !closed.matches(&info(5100, 4343)),
        "同一个端口上换了一只 = 新的桌宠"
    );
    assert!(!closed.matches(&info(5200, 4242)), "别的端口上的不是它");
    assert!(closed.matches(&Probe::Unresponsive { port: 5100 }));
    assert!(!closed.matches(&Probe::Unresponsive { port: 5200 }));
    assert!(!closed.matches(&Probe::Gone));

    // 关闭时正挂着（进程号未知）：只按端口认
    let suspended = ClosedPet {
        pid: None,
        port: 5100,
    };
    assert!(suspended.matches(&info(5100, 4343)));
    assert!(!suspended.matches(&info(5200, 4343)));
}

#[test]
fn closed_pet_is_proven_gone_only_when_its_port_no_longer_answers() {
    let closed = ClosedPet {
        pid: Some(4242),
        port: 5100,
    };
    assert!(closed.proven_gone(&Probe::Gone, Some(5100)));
    assert!(
        !closed.proven_gone(&Probe::Gone, Some(5200)),
        "端口文件已经换了主人：证明不了旧的那只走了"
    );
    assert!(!closed.proven_gone(&Probe::Gone, None));
    assert!(!closed.proven_gone(&Probe::Unresponsive { port: 5100 }, Some(5100)));
    assert!(!closed.proven_gone(
        &Probe::Alive(PetInfo {
            port: 5100,
            pid: 4242,
            managed: true,
            version: String::new()
        }),
        Some(5100)
    ));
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

    // 启动途中连点唤出同理
    let rig = Rig::new("no-double-starting");
    rig.start();
    assert!(wait_until(T, || rig.executor.launches() == 1));
    for _ in 0..5 {
        let _ = rig.rt.request_launch();
    }
    let snap = running(&rig);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(rig.executor.launches(), 1, "启动途中的唤出请求不应再拉一个");
    assert_eq!(rig.rt.snapshot().pid, snap.pid);
}

#[test]
fn recent_entries_are_capped_and_newest_first() {
    let rig = Rig::new("recent");
    rig.start();
    running(&rig);
    for _ in 0..5 {
        let pet = rig.executor.pets().last().cloned().expect("应有假桌宠");
        pet.broadcast_quit(None);
        pet.kill();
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

// ---------------------------------------------------------------------------
// 崩溃 / 丢失 / 熔断
// ---------------------------------------------------------------------------

#[test]
fn crash_is_relaunched_after_waiting_for_a_successor() {
    let rig = Rig::new("crash");
    rig.start();
    running(&rig);
    // 崩溃：连接断开、没有任何事件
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
            .any(|t| t.starts_with("丢失桌宠：事件连接已断开")),
        "{texts:?}"
    );
}

#[test]
fn quit_with_reason_is_treated_as_a_crash() {
    let rig = Rig::new("quit-reason");
    rig.start();
    running(&rig);
    let pet = rig.executor.pets()[0].clone();
    // 托管桌宠失去监督者时自己退出（带 reason）——壳这边是崩溃类
    pet.broadcast_quit(Some("supervisor_lost"));
    pet.kill();

    assert!(wait_pid(&rig, 5002), "带 reason 的退出应重拉");
    let snap = rig.rt.snapshot();
    assert_eq!(snap.restarts, 1);
    assert_eq!(rig.executor.launches(), 2);
    let texts = recent_texts(&snap);
    assert!(
        texts
            .iter()
            .any(|t| t.contains("桌宠退出了（supervisor_lost）")),
        "{texts:?}"
    );
    assert!(
        !texts.iter().any(|t| t.contains("用户关闭了桌宠")),
        "{texts:?}"
    );
}

#[test]
fn child_exit_waits_for_the_panic_restart_successor() {
    let rig = Rig::new("successor");
    // 执行体的 panic 兜底：子进程很快退出，一会儿之后出现一个后继桌宠
    rig.executor
        .set_behavior(Behavior::SuccessorAfter(Duration::from_millis(150)));
    rig.start();
    let snap = running(&rig);

    assert_eq!(snap.pid, Some(7000), "应接管执行体自己拉起的后继");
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

#[test]
fn an_unanswering_connection_is_detected_and_never_doubled() {
    let rig = Rig::new("muted");
    rig.start();
    running(&rig);
    let pet = rig.executor.pets()[0].clone();
    // 连接半开 / 桌宠服务线程停摆：保活发出去什么都不回
    pet.set_muted(true);

    assert!(
        wait_until(T, || {
            recent_texts(&rig.rt.snapshot())
                .iter()
                .any(|t| t.contains("保活无应答"))
        }),
        "保活超时应判出连接已不可用：{:?}",
        recent_texts(&rig.rt.snapshot())
    );

    // 握手仍然成立 = 桌宠还在场：只接管、绝不拉第二个实例
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(rig.executor.launches(), 1, "桌宠还在场时不应拉起第二个实例");
    assert_eq!(rig.executor.pets().len(), 1);
}

// ---------------------------------------------------------------------------
// 挂起态（锁屏 / 睡眠）
// ---------------------------------------------------------------------------

#[test]
fn suspended_pet_is_adopted_and_recovers_when_it_wakes() {
    let rig = Rig::new("suspended");
    let pet = rig.executor.track(FakePet::start(&rig.port_file, 4242));
    // 锁屏 / 睡眠：握手成立，引擎不应答
    pet.set_suspended(true);
    rig.start();
    let snap = running(&rig);

    assert_eq!(snap.pid, None, "挂起态读不到进程号");
    assert!(snap.port.is_some(), "监听端口已知");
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
    let pet = rig.executor.track(FakePet::start(&rig.port_file, 4242));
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
    pet.broadcast_quit(None);
    pet.kill();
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
    // 保活间隔拉到很长：状态请求只可能来自「踢一脚」
    let timing = Timing {
        keepalive_interval: Duration::from_secs(60),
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
    assert_eq!(pet.connection_count(), 1, "只应有一条监督者连接");
    assert_eq!(count(&pet.commands(), SUPERVISOR_HELLO), 1, "不应重复握手");

    let before = count(&pet.commands(), protocol::STATE_LINE);
    assert!(
        !wait_until(Duration::from_millis(300), || {
            count(&pet.commands(), protocol::STATE_LINE) > before
        }),
        "保活间隔很长：没有踢一脚就不该有状态请求"
    );
    assert!(rig.rt.kick());
    assert!(
        wait_until(T, || count(&pet.commands(), protocol::STATE_LINE) > before),
        "踢一脚应立刻重读一次状态"
    );
}

#[test]
fn stop_disconnects_without_quit() {
    let rig = Rig::new("stop");
    rig.start();
    running(&rig);
    let pet = rig.executor.pets()[0].clone();

    assert!(rig.rt.stop(), "停机应在一轮等待内完成");
    assert_eq!(rig.rt.phase(), Phase::Stopped);
    assert!(
        wait_until(T, || pet.connection_count() == 0),
        "监督者连接应已断开（实际 {} 条）",
        pet.connection_count()
    );
    let commands = pet.commands();
    assert!(
        !commands.iter().any(|c| c.contains("quit")),
        "停机只断开连接，不应发 quit：{commands:?}"
    );
    let snap = rig.rt.snapshot();
    assert_eq!(snap.pid, None);
    assert_eq!(snap.last_error, None, "停机不是错误");
    assert!(
        recent_texts(&snap)[0].contains("桌宠插件已停机（桌宠本身保持原样）"),
        "{:?}",
        recent_texts(&snap)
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
    let rig = Rig::new("stop-starting");
    // 子进程迟迟不退出、也迟迟不出端口：停在「等端口握手」里
    rig.executor
        .set_behavior(Behavior::DieAfter(Duration::from_secs(30)));
    rig.start();
    assert!(wait_until(T, || rig.executor.launches() == 1));
    assert_eq!(rig.rt.phase(), Phase::Starting);

    assert!(rig.rt.stop(), "启动途中停机也应在一轮等待内完成");
    assert_eq!(rig.rt.phase(), Phase::Stopped);
}

#[test]
fn two_runtimes_adopt_the_same_pet() {
    // 两个网关（或网关重启后的新旧监督线程交叠）指向同一个端口文件：
    // 都只接管、谁也不拉起；一方停机不影响另一方
    let rig = Rig::new("two-supervisors");
    rig.executor.track(FakePet::start(&rig.port_file, 4242));
    let other = StopOnDrop(Runtime::with_session_probe(
        rig.port_file.clone(),
        fast_timing(),
        || Some(true),
    ));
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

    // 一方停机：只断开自己的连接；另一方照常在位，谁也不拉起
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
        "port",
        "restarts",
        "consecutive_failures",
        "last_error",
        "last_event",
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
