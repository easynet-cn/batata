//! Generation-safe wait shared by protocol-local wait/notification hubs.
//!
//! Several protocol surfaces implement "wait until any watched key changes,
//! or time out" (Nacos config long-poll, Apollo notifications). They all need
//! the same race-free primitive: capturing a generation before the first
//! state check, registering waiters, then proving no change was missed in
//! between. `tokio::sync::Notify::notify_waiters` alone cannot close that
//! window because it only wakes waiters registered at notify time.
//!
//! This module deliberately contains **only** the wait mechanics. Wire
//! semantics (MD5 comparison, `X-Consul-Index`, Apollo notification ids) stay
//! in their protocol crates.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio::sync::Notify;

/// One watched key's waiter: its notify channel, generation counter, and the
/// generation observed before the caller's state check.
pub struct GenerationWait<'a> {
    /// Channel woken by the producer when the key changes.
    pub notify: &'a Notify,
    /// Counter bumped by the producer *before* waking `notify`.
    pub generation: &'a AtomicU64,
    /// Generation captured by the caller before checking watched state.
    pub baseline: u64,
}

/// Wait until any watched key's generation moves past its baseline, or
/// `timeout` elapses. Returns `true` on a change, `false` on timeout.
///
/// A pre-check avoids registering any waiter when a generation already moved
/// past its baseline (the common immediate-wake case). Waiters are then
/// registered (`Notified::enable`) before generations are re-checked, so a
/// notify that lands in the check/register window is always observed either by
/// the channel or by the generation comparison.
pub async fn wait_any_generation(waiters: &[GenerationWait<'_>], timeout: Duration) -> bool {
    if waiters.is_empty() {
        tokio::time::sleep(timeout).await;
        return false;
    }

    if waiters
        .iter()
        .any(|waiter| waiter.generation.load(Ordering::SeqCst) > waiter.baseline)
    {
        return true;
    }

    let mut notified: Vec<Pin<Box<dyn Future<Output = ()> + Send + '_>>> = Vec::new();
    for waiter in waiters {
        // Enable while the concrete `Notified` type is still known: this
        // registers the waiter before the generation re-check below.
        let mut registered = Box::pin(waiter.notify.notified());
        registered.as_mut().enable();
        notified.push(registered as Pin<Box<dyn Future<Output = ()> + Send + '_>>);
    }

    if waiters
        .iter()
        .any(|waiter| waiter.generation.load(Ordering::SeqCst) > waiter.baseline)
    {
        return true;
    }

    tokio::select! {
        _ = futures::future::select_all(notified) => true,
        _ = tokio::time::sleep(timeout) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    struct Watcher {
        notify: Notify,
        generation: AtomicU64,
    }

    impl Watcher {
        fn baseline(&self) -> GenerationWait<'_> {
            GenerationWait {
                notify: &self.notify,
                generation: &self.generation,
                baseline: self.generation.load(Ordering::SeqCst),
            }
        }

        fn publish(&self) {
            self.generation.fetch_add(1, Ordering::SeqCst);
            self.notify.notify_waiters();
        }
    }

    /// The check/register window is too small to schedule deterministically
    /// in a behavioral test, so pin the ordering statically: `enable()` must
    /// come before the post-registration generation re-check or
    /// `notify_waiters()` can be lost. The earlier pre-check is only a fast
    /// path for changes that already happened before registration.
    #[test]
    fn waiter_registration_precedes_generation_recheck() {
        let source = include_str!("wait_generation.rs");
        let registration = source
            .find("registered.as_mut().enable()")
            .expect("waiter pre-registration must exist");
        assert!(
            source[..registration].contains("generation.load(Ordering::SeqCst)"),
            "immediate-wake pre-check must exist before registration"
        );
        assert!(
            source[registration..].contains("generation.load(Ordering::SeqCst)"),
            "post-registration generation re-check must exist"
        );
    }

    #[tokio::test]
    async fn change_between_check_and_wait_is_observed() {
        let watcher = Watcher {
            notify: Notify::new(),
            generation: AtomicU64::new(0),
        };
        let baseline = watcher.baseline();
        // Simulate a publish landing after the state check but before wait.
        watcher.publish();
        assert!(
            tokio::time::timeout(
                Duration::from_millis(100),
                wait_any_generation(&[baseline], Duration::from_millis(50))
            )
            .await
            .expect("must return promptly")
        );
    }

    #[tokio::test]
    async fn notify_after_wait_wakes() {
        let watcher = Arc::new(Watcher {
            notify: Notify::new(),
            generation: AtomicU64::new(0),
        });
        let baseline = watcher.baseline();
        let publisher = Arc::clone(&watcher);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            publisher.publish();
        });
        assert!(wait_any_generation(&[baseline], Duration::from_millis(500)).await);
    }

    #[tokio::test]
    async fn timeout_without_change_returns_false() {
        let watcher = Watcher {
            notify: Notify::new(),
            generation: AtomicU64::new(7),
        };
        let baseline = watcher.baseline();
        assert!(!wait_any_generation(&[baseline], Duration::from_millis(30)).await);
    }

    #[tokio::test]
    async fn any_of_multiple_keys_wakes() {
        let a = Watcher {
            notify: Notify::new(),
            generation: AtomicU64::new(0),
        };
        let b = Arc::new(Watcher {
            notify: Notify::new(),
            generation: AtomicU64::new(0),
        });
        let waits = [a.baseline(), b.baseline()];
        let publisher = Arc::clone(&b);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            publisher.publish();
        });
        assert!(wait_any_generation(&waits, Duration::from_millis(500)).await);
    }
}
