//! Process-local wake-up accelerator for Apollo long-polling.
//!
//! The **truth source** for notification ids is the persisted
//! `ReleaseMessage` store (see [`super::release_message_service`]) — exactly
//! like upstream, where `NotificationControllerV2` reads ids from the DB cache
//! and only uses `DeferredResult`s to suspend requests. This hub plays the
//! DeferredResult role: it registers waiters under watch keys
//! (`appId+cluster+namespace`) and wakes them when this node publishes.
//! Restart-safe: ids survive in the store, so a client that missed a wake-up
//! still sees the newer id on its next poll.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use batata_plugin::wait_generation::{GenerationWait, wait_any_generation};
use tokio::sync::Notify;

/// State for one watch key. The generation is bumped by `notify` before the
/// waiters are woken, so a poll that registers between the DB check and the
/// wake still observes the change through the shared generation-safe wait.
#[derive(Default)]
struct KeyState {
    generation: Arc<AtomicU64>,
    waiters: Vec<Arc<Notify>>,
}

#[derive(Default)]
/// Represents the `ApolloNotificationHub` entity.
pub struct ApolloNotificationHub {
    waiters: Mutex<HashMap<String, KeyState>>,
}

/// A registered long-poll waiter with the generation snapshot it must check.
pub struct WaitRegistration {
    notify: Arc<Notify>,
    tracked: Vec<(Arc<AtomicU64>, u64)>,
}

impl WaitRegistration {
    /// Suspend until any watched key publishes or `timeout` elapses.
    pub async fn wait(&self, timeout: Duration) -> bool {
        let waits = self
            .tracked
            .iter()
            .map(|(generation, baseline)| GenerationWait {
                notify: self.notify.as_ref(),
                generation: generation.as_ref(),
                baseline: *baseline,
            })
            .collect::<Vec<_>>();
        wait_any_generation(&waits, timeout).await
    }
}

impl ApolloNotificationHub {
    /// Creates a new `ApolloNotificationHub`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register one waiter under every watch key and snapshot each key's
    /// generation. Call BEFORE reading the persisted latest-ids, matching
    /// upstream's deferred-result registration order.
    pub fn register_with_generations(&self, keys: &[String]) -> WaitRegistration {
        let notify = Arc::new(Notify::new());
        let mut tracked = Vec::new();
        let mut waiters = self.waiters.lock().unwrap_or_else(|e| e.into_inner());
        for key in keys {
            let state = waiters.entry(key.clone()).or_default();
            tracked.push((
                Arc::clone(&state.generation),
                state.generation.load(Ordering::SeqCst),
            ));
            state.waiters.push(Arc::clone(&notify));
        }
        WaitRegistration { notify, tracked }
    }

    /// Backwards-compatible registration for callers that only need a wake
    /// channel. New long-poll paths should use `register_with_generations`.
    pub fn register(&self, keys: &[String]) -> Arc<Notify> {
        self.register_with_generations(keys).notify
    }

    fn unregister(&self, keys: &[String], notify: &Arc<Notify>) {
        let mut waiters = self.waiters.lock().unwrap_or_else(|e| e.into_inner());
        for key in keys {
            if let Some(state) = waiters.get_mut(key) {
                state.waiters.retain(|n| !Arc::ptr_eq(n, notify));
                if state.waiters.is_empty() {
                    waiters.remove(key);
                }
            }
        }
    }

    /// Suspend until any watched key is notified or `timeout` elapses.
    /// Returns `true` when woken by a publish, `false` on timeout (304).
    pub async fn wait_any(&self, keys: &[String], timeout: Duration) -> bool {
        if keys.is_empty() {
            let _ = tokio::time::timeout(timeout, std::future::pending::<()>()).await;
            return false;
        }
        let registration = self.register_with_generations(keys);
        let woken = registration.wait(timeout).await;
        self.unregister(keys, &registration.notify);
        woken
    }

    /// Wake every poller watching this watch key ("appId+cluster+namespace").
    pub fn notify(&self, watch_key: &str) {
        let state = self
            .waiters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(watch_key);
        if let Some(state) = state {
            state.generation.fetch_add(1, Ordering::SeqCst);
            for notify in state.waiters {
                notify.notify_waiters();
            }
        }
    }

    /// Wake pollers for an appId/cluster/namespace triple.
    pub fn notify_namespace(&self, app_id: &str, cluster: &str, namespace_name: &str) {
        self.notify(&format!(
            "{}{}{}{}{}",
            app_id,
            crate::service::release_message_service::CLUSTER_NAMESPACE_SEPARATOR,
            cluster,
            crate::service::release_message_service::CLUSTER_NAMESPACE_SEPARATOR,
            namespace_name
        ));
    }
}
static HUB: OnceLock<Arc<ApolloNotificationHub>> = OnceLock::new();

/// Process-global notification hub.
pub fn hub() -> Arc<ApolloNotificationHub> {
    HUB.get_or_init(|| Arc::new(ApolloNotificationHub::new()))
        .clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn wait_any_wakes_on_notify() {
        let hub = Arc::new(ApolloNotificationHub::new());
        let keys = vec!["app+default+namespace".to_string()];
        let hub_clone = Arc::clone(&hub);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            hub_clone.notify("app+default+namespace");
        });
        assert!(hub.wait_any(&keys, Duration::from_millis(500)).await);
    }

    #[tokio::test]
    async fn wait_any_times_out_without_notify() {
        let hub = ApolloNotificationHub::new();
        let keys = vec!["app+default+namespace".to_string()];
        assert!(!hub.wait_any(&keys, Duration::from_millis(30)).await);
    }

    #[tokio::test]
    async fn wait_any_wakes_on_any_watched_key() {
        let hub = Arc::new(ApolloNotificationHub::new());
        let keys = vec!["app+default+one".to_string(), "app+default+two".to_string()];
        let publisher = Arc::clone(&hub);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            publisher.notify("app+default+two");
        });
        assert!(hub.wait_any(&keys, Duration::from_millis(500)).await);
    }

    #[tokio::test]
    async fn notify_without_keys_uses_timeout_path() {
        let hub = ApolloNotificationHub::new();
        assert!(!hub.wait_any(&[], Duration::from_millis(20)).await);
    }
}
