//! 终态令牌等待点 helper 回归锁（BUG-20261115-023）。
//!
//! 测试纪律：**不 spawn 生产循环本体**——run_sweep_once 解析真实 workspace
//! 路径会误扫真实目录；profile sweeper 有 OnceLock spawn-once 不可重入；
//! NOTIFY_DB 是进程级槽会跨测试串扰。只测 helper 机制本身（语义契约：
//! 前置短路 / select 双臂 / 取消优先 / 全局令牌单实例），调用点统一一行
//! `if !terminal_loop_tick(token, wait).await { break; }` 形态由五调用点
//! 目检 + 本 helper 契约覆盖。
//!
//! **全局令牌在测试里绝不可 cancel**（首轮全量套件实录）：CancellationToken
//! 无复位，libtest 并行调度下 cancel 全局令牌会杀死同进程内任何正在
//! terminal_loop_tick 里 park 的生产循环测试（pa2 board watcher 断言假红）。
//! 全局面只测指针同一性（单实例），cancel 幂等性用局部令牌证明。
//!
//! 纪律边界（2026-11-16 补记）：「不可 cancel」只约束**直接**取消；run_runtime
//! 全链七测试（run_runtime_full_cycle_guardian_off / guardian_* 族）跑到
//! Step 24 会经 `cancel_terminal_tasks()` **结构性**取消全局令牌——那是它们
//! 的测试目的（排空窗防 timer panic），不可规避。后果：OnceLock 无复位，
//! 排其后的测试里 spawn 的常驻循环首 tick 即死（pa2 假红实录，配对复现
//! 「毒源 + 受害者同进程两线程必红、单跑恒绿」）。因此**令牌活性在本进程
//! 内不可断言**（下方单实例测试只测指针同一性，不测 `is_cancelled()==false`
//! ）；受影响的生产循环断言须自带干涉回落（见 tests.rs pa2 干涉回落臂）。

use std::future::pending;
use std::time::Duration;

use tokio_util::sync::CancellationToken;

use super::shutdown::{terminal_cancel_token, terminal_loop_tick};

/// 预取消 + 永不 ready 的 wait：前置检查短路，立即 false 不 park。
#[tokio::test]
async fn test_terminal_tick_pre_cancelled_short_circuits() {
    let token = CancellationToken::new();
    token.cancel();
    let started = std::time::Instant::now();
    assert!(!terminal_loop_tick(&token, pending::<()>()).await);
    assert!(started.elapsed() < Duration::from_secs(1));
}

/// 活令牌 + 永不 ready 的 wait，等待期间另一任务 cancel：select cancelled
/// 臂胜出，返回 false（调用方据此 break，不再 re-park timer）。
#[tokio::test]
async fn test_terminal_tick_cancel_during_wait_returns_false() {
    let token = CancellationToken::new();
    let canceler = token.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        canceler.cancel();
    });
    assert!(!terminal_loop_tick(&token, pending::<()>()).await);
}

/// 活令牌 + 已 ready 的 wait：正常一拍，返回 true（调用方继续本拍）。
#[tokio::test]
async fn test_terminal_tick_ready_wait_returns_true() {
    let token = CancellationToken::new();
    assert!(terminal_loop_tick(&token, std::future::ready(())).await);
    // 令牌未消费——后续拍仍正常（终态前循环活性不受影响）。
    assert!(terminal_loop_tick(&token, std::future::ready(())).await);
}

/// 取消优先于已 ready 的 wait：收口语义优先于最后一拍工作量。
#[tokio::test]
async fn test_terminal_tick_cancel_preempts_ready_wait() {
    let token = CancellationToken::new();
    token.cancel();
    assert!(!terminal_loop_tick(&token, std::future::ready(())).await);
}

/// 统一停机信号面注册契约（BUG-20261211-003）：平台可用信号全部注册
/// 成功（SIGTERM/SIGHUP 或 CTRL_CLOSE/LOGOFF/SHUTDOWN）且 drop（注销订阅）
/// 无 panic。`wait()` 阻塞语义不可在测试内调用（挂死）；注册/drop 是
/// run_runtime 信号臂在 spawn 后首个 await 前的真实执行面——注册失败
/// expect panic 即停机臂死亡，本测试钉住「注册 API 与信号集在本仓库
/// tokio 配置下可用」。信号 slot 为 per-signal/per-event 独立实例，
/// 与同进程其他测试无串扰（本文件不消费全局令牌，符合模块纪律）。
#[tokio::test]
async fn test_shutdown_signal_set_register_and_drop() {
    let set = super::shutdown::ShutdownSignalSet::register();
    // 注册成功即通过（expect panic = 红）；显式 drop 走注销路径。
    drop(set);
}

/// Ctrl+C 臂并发注册不冲突：register + ctrl_c() 各自独立订阅槽
/// （tokio per-event broadcast），两次注册无 panic 且互不挤掉。
#[tokio::test]
async fn test_shutdown_signal_set_coexists_with_ctrl_c() {
    let _set = super::shutdown::ShutdownSignalSet::register();
    let _ctrl = tokio::signal::ctrl_c();
    // 双活注册完成即通过——run_runtime 信号臂（set.wait 内联 ctrl_c 臂）
    // 与其他组件对 ctrl_c 的独立监听（cluster.rs watch / quic.rs）共存。
}

/// 全局令牌：单实例契约——`terminal_cancel_token()` 重复取回同一指针
/// （27 个调用点 + 收口点消费的是同一个 OnceLock 实例，cancel 才能一次
/// 触达全部循环）。cancel 幂等性（双重调用无害）用**局部令牌**证明——
/// 全局令牌在测试里不可直接 cancel（见模块文档测试纪律）。
/// 令牌活性（`!is_cancelled()`）**不可断言**：run_runtime 全链七测试的
/// Step 24 会结构性取消它（OnceLock 无复位），libtest 并行下本测试排在
/// 其后即见已取消态——断言活性反而是颗排位雷（2026-11-16 摘除）。
#[tokio::test]
async fn test_global_terminal_token_single_instance() {
    let a = terminal_cancel_token();
    let b = terminal_cancel_token();
    assert!(
        std::ptr::eq(a, b),
        "terminal_cancel_token 必须返回同一 OnceLock 实例"
    );
    // cancel 幂等性（局部令牌）：双重 cancel 不 panic、状态一致为已取消。
    let local = CancellationToken::new();
    local.cancel();
    local.cancel();
    assert!(local.is_cancelled());
    assert!(!terminal_loop_tick(&local, pending::<()>()).await);
}

// ── run_loop_driver 家族回归锁（R1988 / BUG-20261120-007）────────────────
//
// 模块纪律注记（「不 spawn 生产循环本体」三条原因逐一核对）：run_loop_driver
// 的 loops_dir **参数化**（tempdir 不触真实 workspace）、无 OnceLock spawn-once、
// 无进程级槽（bus/estop/conv_router 全部局部构造）——与 run_board_change_watcher
// （pa2）同款可注入口，spawn 本体安全。令牌一律**局部**（全局令牌绝不可
// cancel，见上）。timeout(5s) 是活锁兜底：旧行为（驱动器不消费令牌）下两则
// 都 timeout FAIL（红证形态——2026-11-20 实录 Elapsed）。
#[cfg(feature = "loop")]
mod loop_driver_family {
    use std::sync::Arc;
    use std::time::Duration;

    use tempfile::TempDir;
    use tokio_util::sync::CancellationToken;

    use nemesis_agent::estop::EstopState;
    use nemesis_bus::MessageBus;
    use nemesis_loop::{LoopState, LoopStatus, list_loops, save_loop};
    use nemesis_web::ConvRouter;

    use super::super::post_agent::{loop_driver_sweep_once, run_loop_driver};

    fn spawn_args(
        dir: &TempDir,
        token: CancellationToken,
    ) -> (
        std::path::PathBuf,
        Arc<MessageBus>,
        Arc<ConvRouter>,
        Arc<EstopState>,
        Option<Arc<nemesis_data::DataStore>>,
        CancellationToken,
    ) {
        (
            dir.path().to_path_buf(),
            Arc::new(MessageBus::new()),
            Arc::new(ConvRouter::new()),
            Arc::new(EstopState::new()),
            None,
            token,
        )
    }

    /// 预取消：spawn 前已终态 → 前置检查短路，驱动器零工作退出。
    /// 正面证据：目录里已到期的 loop **未被唤醒改写**（status 仍 Active、
    /// next_wake 原值、零 progress——旧驱动器会立即 Wake→注入→改写）。
    #[tokio::test]
    async fn loop_driver_pre_cancelled_exits_immediately_zero_work() {
        let dir = TempDir::new().expect("tempdir");
        let now = 1_000_000_000i64;
        let mut st = LoopState::new(
            "L99".into(),
            "预取消零工作验证".into(),
            "agent:main:session:gone".into(),
            now,
        );
        st.next_wake_ms = Some(now - 1_000); // 已到期：未换装的旧驱动器会立刻唤醒
        save_loop(dir.path(), &st).expect("seed loop state");

        let token = CancellationToken::new();
        token.cancel(); // 预取消：spawn 前已终态 → 不得进入任何 sweep

        let (d, bus, router, estop, ds, token) = spawn_args(&dir, token);
        tokio::time::timeout(
            Duration::from_secs(5),
            run_loop_driver(d, bus, router, estop, ds, token),
        )
        .await
        .expect("预取消后驱动器必须立即退出（不 re-park 10s tick）");

        // 零工作正面证据：到期 loop 原样（未 Wake/Park/落盘）。
        let d = dir.path().to_path_buf();
        let states = list_loops(&d);
        assert_eq!(states.len(), 1, "loop 文件不得增删");
        assert_eq!(states[0].id, "L99");
        assert_eq!(states[0].status, LoopStatus::Active, "不得被置 Parked");
        assert_eq!(
            states[0].next_wake_ms,
            Some(now - 1_000),
            "到期锚不得被消费"
        );
        assert_eq!(states[0].spent.turns, 0, "不得注入唤醒");
    }

    /// BUG-20261214-021 回归锁：注入被总线拒绝 → 不落账不烧预算（Err
    /// 整体放弃 = 盘上状态原样保留），下一拍注入被接受 → 补投成功。
    /// 突变验证：驱动器注入臂改回 fire-and-forget（拒绝也算成功落账）
    /// 本测必红（第一拍后 turns=1、next_wake 被消费）。
    #[tokio::test]
    async fn loop_driver_inject_rejected_no_burn_then_retry_heals() {
        let dir = TempDir::new().expect("tempdir");
        let now = 1_000_000_000i64;
        let mut st = LoopState::new(
            "L7".into(),
            "注入拒绝重试验证".into(),
            "agent:main:session:fake".into(),
            now,
        );
        st.next_wake_ms = Some(now - 1_000); // 已到期
        save_loop(dir.path(), &st).expect("seed loop state");

        // 第一拍：注入被总线拒绝（零订阅者形态）——盘上状态必须原样。
        let rejected = |_: &str, _: &str| super::super::post_agent::LoopInjectOutcome::Rejected;
        loop_driver_sweep_once(dir.path(), &rejected, false, None, now).await;
        let states = list_loops(dir.path());
        assert_eq!(states.len(), 1);
        assert_eq!(
            states[0].spent.turns, 0,
            "拒绝注入不得烧 turn（Err = 整体放弃写盘）"
        );
        assert_eq!(
            states[0].next_wake_ms,
            Some(now - 1_000),
            "到期锚必须保留（下一拍重试补投）"
        );
        assert_eq!(states[0].status, LoopStatus::Active);
        assert!(
            states[0].progress_log.is_empty(),
            "未投递不得留 wake progress 痕"
        );

        // 第二拍：注入被接受（agent 订阅恢复）→ 补投成功。
        let accepted = |_: &str, _: &str| super::super::post_agent::LoopInjectOutcome::Accepted;
        loop_driver_sweep_once(dir.path(), &accepted, false, None, now).await;
        let states = list_loops(dir.path());
        assert_eq!(states[0].spent.turns, 1, "重试拍必须补投成功（turn 消费）");
        assert_eq!(states[0].next_wake_ms, None, "一次性排程唤醒后清空");
        assert_eq!(
            states[0].progress_log.len(),
            1,
            "补投成功留一条 wake progress"
        );
    }

    /// park 中取消：驱动器 park 在 10s tick 上，100ms 后 cancel——令牌臂
    /// 优先于下一拍 tick，及时退出（取消语义不吞整拍工作量）。
    #[tokio::test]
    async fn loop_driver_cancel_during_park_exits_promptly() {
        let dir = TempDir::new().expect("tempdir");
        let token = CancellationToken::new();
        let (d, bus, router, estop, ds, driver_token) = spawn_args(&dir, token.clone());
        let handle = tokio::spawn(run_loop_driver(d, bus, router, estop, ds, driver_token));
        // 进 park 窗口后再 cancel（首拍 sweep 已完成——空目录零工作）。
        tokio::time::sleep(Duration::from_millis(100)).await;
        token.cancel();
        tokio::time::timeout(Duration::from_secs(5), handle)
            .await
            .expect("cancel 后驱动器必须及时退出（令牌臂优先于下一拍）")
            .expect("驱动器任务正常收尾");
    }

    /// BUG-20261215-006 回归锁：SessionMissing 停车保留 cron——resume 后
    /// sweep 自愈块按表达式重排（不再僵尸 active），到期投递仍失败则诚实
    /// re-park 且 cron 再保留。突变验证：驱动器 SessionMissing 臂改回清
    /// cron，本测自愈步必红（next_wake 恒 None）。
    #[tokio::test]
    async fn loop_driver_session_missing_park_retains_cron_self_heals_on_resume() {
        let dir = TempDir::new().expect("tempdir");
        let base = 1_000_000_000_000i64; // 2001-09-09T01:46:40Z（对齐分钟边界内）
        let mut st = LoopState::new(
            "L8".into(),
            "会话缺席 cron 保留验证".into(),
            "agent:main:session:deleted".into(),
            base,
        );
        st.cron = Some("* * * * *".into()); // 每分钟
        st.next_wake_ms = Some(base - 1_000); // 已到期
        save_loop(dir.path(), &st).expect("seed loop state");

        // 第一拍：到期唤醒 → 注入目标会话缺席 → park。
        let missing =
            |_: &str, _: &str| super::super::post_agent::LoopInjectOutcome::SessionMissing;
        loop_driver_sweep_once(dir.path(), &missing, false, None, base).await;
        {
            let states = list_loops(dir.path());
            assert_eq!(states[0].status, LoopStatus::Parked, "会话缺席必须停车");
            assert_eq!(
                states[0].cron.as_deref(),
                Some("* * * * *"),
                "BUG-20261215-006：SessionMissing 停车必须保留 cron（排程保留 ≠ 排程作废）"
            );
            assert_eq!(
                states[0].next_wake_ms, None,
                "停车后 next_wake 清空（resume 自愈重排）"
            );
        }

        // 第二拍：人 resume（CLI/WSAPI 同源 update_loop 语义）→ sweep 自愈
        // 块按 cron 重算 next_wake **并持久化**（BUG-20261215-006 第二层：
        // 旧形态 None 出口不落盘，重算值每拍丢弃、恒跳步 due 永假——生产
        // 路径永不唤醒；单测复用内存 st 故绿）。
        let resumed = nemesis_loop::update_loop(dir.path(), "L8", |s| {
            if s.status != LoopStatus::Paused && s.status != LoopStatus::Parked {
                return Err("仅 paused/parked 可恢复".into());
            }
            s.status = LoopStatus::Active;
            s.push_progress(base + 61_000, "[resumed] 人经测试恢复".to_string());
            Ok(true)
        })
        .expect("resume 必须成功");
        assert_eq!(resumed.status, LoopStatus::Active);
        loop_driver_sweep_once(dir.path(), &missing, false, None, base + 61_000).await;
        {
            let states = list_loops(dir.path());
            assert_eq!(
                states[0].status,
                LoopStatus::Active,
                "重排后的下次唤醒未到期，保持 active"
            );
            assert_eq!(
                states[0].cron.as_deref(),
                Some("* * * * *"),
                "自愈重排不得消费 cron"
            );
            let nw = states[0]
                .next_wake_ms
                .expect("自愈重算必须持久化到盘（僵尸修复核心断言——旧形态 None 出口丢弃重算值）");
            assert!(nw > base + 61_000, "重排值必须是将来时刻（分钟边界）");
        }

        // 第三拍：重排值到期 → 注入仍缺席 → 诚实 re-park，cron 再保留。
        let nw = list_loops(dir.path())[0].next_wake_ms.unwrap();
        loop_driver_sweep_once(dir.path(), &missing, false, None, nw + 1_000).await;
        {
            let states = list_loops(dir.path());
            assert_eq!(states[0].status, LoopStatus::Parked, "投递仍失败必须再停车");
            assert_eq!(
                states[0].cron.as_deref(),
                Some("* * * * *"),
                "re-park 不得消费 cron（周期性诚实重试语义）"
            );
            assert_eq!(states[0].next_wake_ms, None);
        }
    }
}
