//! `proxy_usage::receive_terminal_with_usage_tail` 单测（BUG-20261208-051）：
//! 终帧 usage 尾帧宽限接收的边界态——零等待 / 尾帧并入 / 关流 / 终态后
//! 噪音帧与传输错误 / 挂死有界 / 预算不续命 / 停机。暂停时钟驱动（宽限窗按
//! 虚拟时间瞬过）。

use crate::proxy_usage::{USAGE_TAIL_GRACE, UsageTailOutcome, receive_terminal_with_usage_tail};
use nemesis_providers::failover::FailoverError;
use nemesis_providers::http_provider::StreamChunk;
use nemesis_providers::types::UsageInfo;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// usage 为空的终帧（OpenAI include_usage 形态的 finish 帧）。
fn bare_terminal() -> StreamChunk {
    StreamChunk {
        finish_reason: Some("stop".to_string()),
        ..Default::default()
    }
}

fn usage_info(prompt: i64, completion: i64) -> UsageInfo {
    UsageInfo {
        prompt_tokens: prompt,
        completion_tokens: completion,
        total_tokens: prompt + completion,
        ..Default::default()
    }
}

/// include_usage 尾帧（http_provider 终态后帧闸的转发形态）。
fn usage_tail(prompt: i64, completion: i64) -> Result<StreamChunk, FailoverError> {
    Ok(StreamChunk {
        usage: Some(usage_info(prompt, completion)),
        ..Default::default()
    })
}

fn noise_chunk() -> Result<StreamChunk, FailoverError> {
    Ok(StreamChunk::default())
}

fn noise_error() -> Result<StreamChunk, FailoverError> {
    Err(FailoverError::Unknown {
        provider: "p".to_string(),
        message: "connect error: connection reset".to_string(),
    })
}

/// 上游脚本：`(虚拟延时, 发送项)` 逐条发送；`hold` = 发完后保持发送端
/// 存活不关流（复刻挂死上游）。
fn scripted(
    steps: Vec<(Duration, Result<StreamChunk, FailoverError>)>,
    hold: bool,
) -> mpsc::Receiver<Result<StreamChunk, FailoverError>> {
    let (tx, rx) = mpsc::channel(8);
    tokio::spawn(async move {
        for (delay, item) in steps {
            tokio::time::sleep(delay).await;
            if tx.send(item).await.is_err() {
                return;
            }
        }
        if hold {
            std::future::pending::<()>().await;
        }
    });
    rx
}

fn expect_terminal(out: UsageTailOutcome) -> StreamChunk {
    match out {
        UsageTailOutcome::Terminal(c) => c,
        UsageTailOutcome::Shutdown => panic!("非停机场景必须返回终帧"),
    }
}

#[tokio::test(start_paused = true)]
async fn embedded_usage_returns_without_waiting() {
    // 终帧自带 usage（DeepSeek 等内嵌形态）：零等待、不读上游（迟到的
    // 尾帧 4×宽限窗之后才到，若发生等待虚拟时间会前进）。
    let mut rx = scripted(vec![(USAGE_TAIL_GRACE * 4, usage_tail(99, 99))], true);
    let started = Instant::now();
    let out = receive_terminal_with_usage_tail(
        &mut rx,
        StreamChunk {
            finish_reason: Some("stop".to_string()),
            usage: Some(usage_info(3, 2)),
            ..Default::default()
        },
        &CancellationToken::new(),
    )
    .await;
    assert_eq!(started.elapsed(), Duration::ZERO, "自带 usage 零等待");
    let c = expect_terminal(out);
    assert_eq!(c.finish_reason.as_deref(), Some("stop"));
    let u = c.usage.expect("内嵌 usage 保留");
    assert_eq!((u.prompt_tokens, u.completion_tokens), (3, 2));
}

#[tokio::test(start_paused = true)]
async fn trailing_usage_chunk_merges_into_terminal() {
    // OpenAI include_usage 形态：finish 帧后的 usage 尾帧并入终帧；尾帧一到
    // 即返回，不等关流也不被后续帧覆盖。
    let mut rx = scripted(
        vec![(ms(200), usage_tail(11, 7)), (ms(0), usage_tail(99, 99))],
        false,
    );
    let started = Instant::now();
    let out =
        receive_terminal_with_usage_tail(&mut rx, bare_terminal(), &CancellationToken::new()).await;
    assert_eq!(started.elapsed(), ms(200), "尾帧一到即返回");
    let c = expect_terminal(out);
    assert_eq!(
        c.finish_reason.as_deref(),
        Some("stop"),
        "finish_reason 保持"
    );
    let u = c.usage.expect("尾帧 usage 并入终帧");
    assert_eq!(
        (u.prompt_tokens, u.completion_tokens, u.total_tokens),
        (11, 7, 18)
    );
}

#[tokio::test(start_paused = true)]
async fn channel_close_without_tail_returns_terminal_unchanged() {
    // 上游关流且无尾帧（不带 usage 的端点 / [DONE] 收尾）：立即返回原终帧，
    // usage 仍空——调用方照旧记 0，不造数。
    let mut rx = scripted(vec![], false);
    let started = Instant::now();
    let out =
        receive_terminal_with_usage_tail(&mut rx, bare_terminal(), &CancellationToken::new()).await;
    let elapsed = started.elapsed();
    assert!(
        elapsed < USAGE_TAIL_GRACE,
        "关流即返回，不等满宽限窗：{elapsed:?}"
    );
    let c = expect_terminal(out);
    assert_eq!(c.finish_reason.as_deref(), Some("stop"));
    assert!(c.usage.is_none());
}

#[tokio::test(start_paused = true)]
async fn post_terminal_error_is_noise_and_wait_continues() {
    // 终态后传输错误 = 噪音（BUG-20261120-003 终态唯一性）：不回灌、不终止
    // 等待，其后的尾帧照收。
    let mut rx = scripted(
        vec![(ms(100), noise_error()), (ms(100), usage_tail(11, 7))],
        false,
    );
    let started = Instant::now();
    let out =
        receive_terminal_with_usage_tail(&mut rx, bare_terminal(), &CancellationToken::new()).await;
    assert_eq!(started.elapsed(), ms(200));
    let u = expect_terminal(out).usage.expect("错误之后的尾帧照收");
    assert_eq!((u.prompt_tokens, u.completion_tokens), (11, 7));
}

#[tokio::test(start_paused = true)]
async fn noise_chunk_before_tail_keeps_waiting() {
    // 终态后无 usage 的帧 = 噪音帧：继续等尾帧。
    let mut rx = scripted(
        vec![(ms(50), noise_chunk()), (ms(50), usage_tail(11, 7))],
        false,
    );
    let started = Instant::now();
    let out =
        receive_terminal_with_usage_tail(&mut rx, bare_terminal(), &CancellationToken::new()).await;
    assert_eq!(started.elapsed(), ms(100));
    let u = expect_terminal(out).usage.expect("噪音帧之后的尾帧照收");
    assert_eq!((u.prompt_tokens, u.completion_tokens), (11, 7));
}

#[tokio::test(start_paused = true)]
async fn error_then_close_returns_promptly_without_usage() {
    // 终态后错误 + 关流、始终无尾帧：按关流即时收口，不等满宽限窗。
    let mut rx = scripted(vec![(ms(100), noise_error())], false);
    let started = Instant::now();
    let out =
        receive_terminal_with_usage_tail(&mut rx, bare_terminal(), &CancellationToken::new()).await;
    assert_eq!(started.elapsed(), ms(100), "关流即返回");
    assert!(expect_terminal(out).usage.is_none());
}

#[tokio::test(start_paused = true)]
async fn hanging_upstream_is_bounded_by_grace() {
    // 上游挂死（不发尾帧也不关流）：宽限窗到点有界收口，终帧原样返回。
    let mut rx = scripted(vec![], true);
    let started = Instant::now();
    let out =
        receive_terminal_with_usage_tail(&mut rx, bare_terminal(), &CancellationToken::new()).await;
    assert_eq!(started.elapsed(), USAGE_TAIL_GRACE, "恰在宽限窗收口");
    let c = expect_terminal(out);
    assert_eq!(c.finish_reason.as_deref(), Some("stop"));
    assert!(c.usage.is_none());
}

#[tokio::test(start_paused = true)]
async fn noise_frames_do_not_extend_grace() {
    // 宽限窗是总预算：持续到来的噪音帧不得逐帧续命。
    let steps = (0..10)
        .map(|_| (ms(400), noise_chunk()))
        .collect::<Vec<_>>();
    let mut rx = scripted(steps, true);
    let started = Instant::now();
    let out =
        receive_terminal_with_usage_tail(&mut rx, bare_terminal(), &CancellationToken::new()).await;
    assert_eq!(started.elapsed(), USAGE_TAIL_GRACE, "噪音帧不重置预算");
    assert!(expect_terminal(out).usage.is_none());
}

#[tokio::test(start_paused = true)]
async fn shutdown_during_grace_returns_shutdown() {
    // 宽限窗内停机令牌触发：Shutdown（调用方走停机臂，不落账）。
    let token = CancellationToken::new();
    let trigger = token.clone();
    tokio::spawn(async move {
        tokio::time::sleep(ms(100)).await;
        trigger.cancel();
    });
    let mut rx = scripted(vec![], true);
    let started = Instant::now();
    let out = receive_terminal_with_usage_tail(&mut rx, bare_terminal(), &token).await;
    assert!(matches!(out, UsageTailOutcome::Shutdown));
    assert_eq!(started.elapsed(), ms(100), "停机即返回，不等宽限窗");
}

#[tokio::test(start_paused = true)]
async fn pre_cancelled_shutdown_wins_over_queued_tail() {
    // 入口前已停机：停机优先于任何已排队的尾帧（零等待）。
    let token = CancellationToken::new();
    token.cancel();
    let mut rx = scripted(vec![(ms(0), usage_tail(11, 7))], false);
    let started = Instant::now();
    let out = receive_terminal_with_usage_tail(&mut rx, bare_terminal(), &token).await;
    assert!(matches!(out, UsageTailOutcome::Shutdown));
    assert_eq!(started.elapsed(), Duration::ZERO);
}
