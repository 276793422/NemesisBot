//! Parallel initialization utilities.
//!
//! Mirrors the Go `parallel.go` errgroup-style parallel initialization
//! using tokio task spawning. **无取消机制**：init 一旦启动就跑到完成，
//! 本模块等全部任务收尾后统一裁决（显式 Err 优先，panic 降级为 Failed
//! 上抛——BUG-20261129-021）。

use std::future::Future;
use std::sync::Arc;
use tokio::sync::Semaphore;

/// Error type for parallel initialization failures.
#[derive(Debug, thiserror::Error)]
pub enum InitError {
    /// One or more initialization functions failed.
    #[error("initialization failed: {0}")]
    Failed(String),

    /// Context was cancelled during initialization.
    #[error("initialization cancelled")]
    Cancelled,
}

/// Run multiple initialization functions in parallel.
///
/// Returns the first error encountered by any init function; explicit `Err`
/// takes precedence over a panic from another init. A panicking init is
/// reported as `InitError::Failed`（BUG-20261129-021：此前 JoinError 被
/// `let _ = handle.await` 吞掉 → Ok(()) 假成功）。无取消机制：init 一旦
/// 启动就跑到完成，本函数等全部收尾后统一裁决。
///
/// This mirrors the Go `parallelInit` using `errgroup.WithContext`.
pub async fn parallel_init<F, Fut>(inits: Vec<F>) -> Result<(), InitError>
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: Future<Output = Result<(), String>> + Send + 'static,
{
    if inits.is_empty() {
        return Ok(());
    }

    let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(inits.len());

    let mut handles = Vec::with_capacity(inits.len());
    for init_fn in inits {
        let tx = tx.clone();
        let handle = tokio::spawn(async move {
            match init_fn().await {
                Ok(()) => {}
                Err(e) => {
                    let _ = tx.send(e).await;
                }
            }
        });
        handles.push(handle);
    }

    // Drop the sender so rx resolves when all tasks complete
    drop(tx);

    // Wait for all tasks to finish, collecting JoinErrors instead of
    // swallowing them（BUG-20261129-021：panic 的 init 不发错误通道，
    // 旧行为 = Ok(()) 假成功）。
    let mut join_failure: Option<String> = None;
    for handle in handles {
        if let Err(join_err) = handle.await {
            join_failure.get_or_insert(join_failure_message(join_err));
        }
    }

    // Check for errors: 显式 Err 优先于 panic 降级
    if let Ok(error) = rx.try_recv() {
        return Err(InitError::Failed(error));
    }
    if let Some(detail) = join_failure {
        return Err(InitError::Failed(detail));
    }

    Ok(())
}

/// JoinError → 可读失败描述（panic payload 降级为字符串保留原文可定位；
/// 非 panic 类 JoinError 即运行期关闭，原样 Display）。
fn join_failure_message(join_err: tokio::task::JoinError) -> String {
    if join_err.is_panic() {
        let payload = join_err.into_panic();
        let detail = if let Some(s) = payload.downcast_ref::<&'static str>() {
            (*s).to_string()
        } else if let Some(s) = payload.downcast_ref::<String>() {
            s.clone()
        } else {
            "non-string panic payload".to_string()
        };
        format!("init task panicked: {}", detail)
    } else {
        format!("init task aborted: {}", join_err)
    }
}

/// Run multiple synchronous initialization functions in parallel.
///
/// Each function is spawned on a blocking thread. Returns the first error
/// encountered by any init function; a panicking init is reported as
/// `InitError::Failed`（BUG-20261129-021 同族修复，见 `parallel_init`）。
pub async fn parallel_init_blocking<F>(inits: Vec<F>) -> Result<(), InitError>
where
    F: FnOnce() -> Result<(), String> + Send + 'static,
{
    if inits.is_empty() {
        return Ok(());
    }

    let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(inits.len());

    let mut handles = Vec::with_capacity(inits.len());
    for init_fn in inits {
        let tx = tx.clone();
        let handle = tokio::task::spawn_blocking(move || match init_fn() {
            Ok(()) => {}
            Err(e) => {
                let _ = tx.blocking_send(e);
            }
        });
        handles.push(handle);
    }

    drop(tx);

    // 同 parallel_init：JoinError 收集上抛（BUG-20261129-021）
    let mut join_failure: Option<String> = None;
    for handle in handles {
        if let Err(join_err) = handle.await {
            join_failure.get_or_insert(join_failure_message(join_err));
        }
    }

    if let Ok(error) = rx.try_recv() {
        return Err(InitError::Failed(error));
    }
    if let Some(detail) = join_failure {
        return Err(InitError::Failed(detail));
    }

    Ok(())
}

/// Run initialization functions one after another (sequential).
///
/// Returns the first error encountered. This is used for components
/// that have ordering dependencies.
pub fn sequential_init<F>(inits: Vec<F>) -> Result<(), InitError>
where
    F: FnOnce() -> Result<(), String>,
{
    for init_fn in inits {
        init_fn().map_err(InitError::Failed)?;
    }
    Ok(())
}

/// A bounded parallel runner that limits concurrency.
///
/// Useful when you need to limit the number of concurrent initializations
/// (e.g., to avoid resource contention).
pub struct BoundedParallelInit {
    semaphore: Arc<Semaphore>,
}

impl BoundedParallelInit {
    /// Create a new bounded parallel runner with the given concurrency limit.
    pub fn new(max_concurrency: usize) -> Self {
        Self {
            semaphore: Arc::new(Semaphore::new(max_concurrency.max(1))),
        }
    }

    /// Run an initialization function with bounded concurrency.
    pub async fn run<F, Fut>(&self, init_fn: F) -> Result<(), InitError>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<(), String>>,
    {
        let _permit = self
            .semaphore
            .acquire()
            .await
            .map_err(|_| InitError::Cancelled)?;

        init_fn().await.map_err(InitError::Failed)
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests;
