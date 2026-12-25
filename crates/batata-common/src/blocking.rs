//! Bounded offload for synchronous CPU/disk work from async workers.
//!
//! Actix HTTP workers each run a single-threaded current-thread Tokio runtime
//! with its own blocking pool (default max 512 threads). Calling blocking
//! RocksDB or bcrypt work directly freezes every request on that worker, while
//! unbounded `spawn_blocking` can multiply thread count by the worker count.
//! `run_blocking` offloads the closure through a process-wide semaphore so
//! blocking concurrency stays bounded regardless of HTTP worker count.

use std::sync::{Arc, OnceLock};
use tokio::sync::Semaphore;

static BLOCKING_SEMAPHORE: OnceLock<Arc<Semaphore>> = OnceLock::new();

/// Maximum number of concurrently executing offloaded blocking jobs.
fn max_blocking_jobs() -> usize {
    std::thread::available_parallelism()
        .map(|n| (n.get() * 2).clamp(4, 64))
        .unwrap_or(16)
}

fn semaphore() -> &'static Arc<Semaphore> {
    BLOCKING_SEMAPHORE.get_or_init(|| Arc::new(Semaphore::new(max_blocking_jobs())))
}

/// Run a synchronous, `Send + 'static` closure on a blocking thread with
/// bounded concurrency.
///
/// The permit is held only for the duration of the closure and released before
/// `run_blocking` returns. Never call this while holding a Tokio/RwLock guard
/// that the closure itself needs.
pub async fn run_blocking<F, T>(f: F) -> T
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let permit = semaphore()
        .clone()
        .acquire_owned()
        .await
        .expect("blocking semaphore closed");
    let joined = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        f()
    })
    .await;
    match joined {
        Ok(value) => value,
        Err(err) => std::panic::resume_unwind(err.into_panic()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocking_concurrency_is_bounded() {
        let limit = max_blocking_jobs();
        assert!((4..=64).contains(&limit));
        assert!(semaphore().available_permits() <= limit);
    }

    #[tokio::test]
    async fn run_blocking_caps_concurrent_blocking_jobs() {
        let limit = max_blocking_jobs();
        let active = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let peak = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut handles = Vec::new();
        for _ in 0..(limit + 8) {
            let active = active.clone();
            let peak = peak.clone();
            handles.push(tokio::spawn(run_blocking(move || {
                let current = active.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                peak.fetch_max(current, std::sync::atomic::Ordering::SeqCst);
                std::thread::sleep(std::time::Duration::from_millis(20));
                active.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
            })));
        }
        for handle in handles {
            handle.await.unwrap();
        }
        assert!(
            peak.load(std::sync::atomic::Ordering::SeqCst) <= limit,
            "bounded blocking pool exceeded its semaphore limit"
        );
    }

    #[tokio::test]
    async fn run_blocking_executes_off_the_async_thread() {
        let async_thread = std::thread::current().id();
        let value = run_blocking(move || (std::thread::current().id(), 42)).await;
        assert_ne!(value.0, async_thread);
        assert_eq!(value.1, 42);
    }

    #[test]
    fn run_blocking_does_not_stall_current_thread_runtime() {
        // Actix HTTP workers use a current-thread runtime: a synchronous bcrypt
        // or RocksDB call would delay this timer until the blocking work ends.
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let blocking = tokio::spawn(run_blocking(|| {
                std::thread::sleep(std::time::Duration::from_millis(150));
            }));
            let timer = tokio::time::timeout(
                std::time::Duration::from_millis(50),
                tokio::time::sleep(std::time::Duration::from_millis(10)),
            )
            .await;
            assert!(timer.is_ok(), "blocking work stalled the async runtime");
            blocking.await.unwrap();
        });
    }

    #[tokio::test]
    async fn run_blocking_releases_permit_after_panic() {
        let before = semaphore().available_permits();
        let result = tokio::spawn(run_blocking(|| -> u32 {
            panic!("intentional blocking panic");
        }))
        .await;
        assert!(result.is_err());
        // Other tests may hold permits concurrently; wait briefly for the
        // panicking closure's permit to be returned to the shared semaphore.
        for _ in 0..100 {
            if semaphore().available_permits() >= before {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("permit was not released after the blocking closure panicked");
    }
}
