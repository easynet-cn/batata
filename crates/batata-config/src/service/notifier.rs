//! Config change notification service
//!
//! Enables server-side waiting for config changes in long-polling listeners.
//! When a config is published/updated/deleted, all waiting listeners for that
//! config key are notified immediately.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use dashmap::DashMap;
use tokio::sync::{Notify, broadcast};

/// Maximum number of tracked notifier entries to prevent unbounded memory growth.
const MAX_NOTIFIER_ENTRIES: usize = 100_000;

/// Capacity of the publish-only broadcast used by downstream materialized views.
const PUBLISH_BROADCAST_CAPACITY: usize = 256;

/// A successful config publish, emitted to subscribers that rebuild derived state.
///
/// Config deletion intentionally does not produce this event: upstream Nacos
/// only notifies its Istio RDS projection on publish, not on delete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigPublishEvent {
    /// Tenant (namespace) that owns the published config.
    pub tenant: String,
    /// Group that owns the published config.
    pub group: String,
    /// Data ID of the published config.
    pub data_id: String,
    /// Comma-separated config tags supplied on the publish request.
    ///
    /// Downstream materialized views need this to mirror upstream Nacos, where
    /// `IstioConfigChangeEvent` is emitted only when `ConfigTagUtil.isIstio`
    /// recognizes an Istio tag.
    pub config_tags: String,
}

/// A single config-key notification entry.
///
/// Pairs the `Notify` used to wake long-polling listeners with a monotonically
/// increasing `generation` counter. The counter lets a waiter detect a change
/// that happened *between* its initial config check and the moment its
/// `notified()` future is polled — a window where `notify_waiters()` would
/// otherwise fire with no registered waiter and the wakeup would be lost (see
/// `crates/batata-config/src/api/v2/listener.rs`).
pub struct NotifyEntry {
    /// The `Notify` used to wake long-polling listeners for this config key.
    pub(crate) notify: Notify,
    generation: AtomicU64,
}

impl NotifyEntry {
    /// Current generation counter (see `ConfigChangeNotifier::notify_change`).
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    /// Borrow the generation counter for the shared generation-safe waiter.
    pub(crate) fn generation_counter(&self) -> &AtomicU64 {
        &self.generation
    }
}

/// Global config change notifier for long-polling support.
///
/// Listeners register interest in specific config keys and wait for notifications.
/// When a config changes, all waiting listeners for that key are woken up.
pub struct ConfigChangeNotifier {
    /// Map of config key -> notification entry
    /// Key format: "{tenant}+{group}+{dataId}"
    notifiers: DashMap<String, Arc<NotifyEntry>>,
    /// Publish-only broadcast for consumers that rebuild derived snapshots.
    publish_tx: broadcast::Sender<ConfigPublishEvent>,
}

impl ConfigChangeNotifier {
    /// Creates a new, empty `ConfigChangeNotifier`.
    pub fn new() -> Self {
        let (publish_tx, _) = broadcast::channel(PUBLISH_BROADCAST_CAPACITY);
        Self {
            notifiers: DashMap::new(),
            publish_tx,
        }
    }

    /// Build config change notification key. Delegates to `batata_common::build_config_key`.
    #[inline]
    pub fn build_key(tenant: &str, group: &str, data_id: &str) -> String {
        batata_common::build_config_key(tenant, group, data_id)
    }

    /// Get or create a Notify entry for a config key.
    /// If the map exceeds MAX_NOTIFIER_ENTRIES, stale entries with no active waiters are evicted.
    pub fn get_or_create(&self, key: &str) -> Arc<NotifyEntry> {
        if let Some(existing) = self.notifiers.get(key) {
            return existing.clone();
        }
        // Evict entries with no active waiters if at capacity
        if self.notifiers.len() >= MAX_NOTIFIER_ENTRIES {
            self.evict_idle_entries();
        }
        self.notifiers
            .entry(key.to_string())
            .or_insert_with(|| {
                Arc::new(NotifyEntry {
                    notify: Notify::new(),
                    generation: AtomicU64::new(0),
                })
            })
            .clone()
    }

    /// Evict notifier entries that have no active waiters (strong_count == 1).
    /// Uses `retain` for atomic check-and-remove, avoiding TOCTOU races where
    /// a waiter acquires the Arc between the check and removal.
    fn evict_idle_entries(&self) {
        self.notifiers
            .retain(|_, notify| Arc::strong_count(notify) > 1);
    }

    /// Notify all waiters for a specific config key
    pub fn notify_change(&self, tenant: &str, group: &str, data_id: &str) {
        let key = Self::build_key(tenant, group, data_id);
        if let Some(entry) = self.notifiers.get(&key) {
            // Bump the generation BEFORE waking waiters so a waiter that
            // re-checks the generation after registering its `notified()`
            // future can detect a change it might otherwise have missed.
            entry.generation.fetch_add(1, Ordering::SeqCst);
            entry.notify.notify_waiters();
        }
    }

    /// Subscribe to successful config publishes.
    ///
    /// Deletions are deliberately excluded so derived Istio RDS state keeps the
    /// upstream Nacos behavior of retaining a route until a later tagged
    /// publish replaces the full RDS response.
    pub fn subscribe_publishes(&self) -> broadcast::Receiver<ConfigPublishEvent> {
        self.publish_tx.subscribe()
    }

    /// Notify waiters and publish subscribers that a config was successfully published.
    pub fn notify_publish(&self, tenant: &str, group: &str, data_id: &str, config_tags: &str) {
        self.notify_change(tenant, group, data_id);
        let _ = self.publish_tx.send(ConfigPublishEvent {
            tenant: tenant.to_string(),
            group: group.to_string(),
            data_id: data_id.to_string(),
            config_tags: config_tags.to_string(),
        });
    }

    /// Current generation counter for a config key.
    ///
    /// Used by long-polling waiters to detect a notification that occurred
    /// before their `notified()` future was polled (lost-wakeup protection).
    pub fn generation(&self, key: &str) -> u64 {
        self.notifiers
            .get(key)
            .map(|e| e.generation.load(Ordering::SeqCst))
            .unwrap_or(0)
    }

    /// Notify changes for multiple config keys at once
    pub fn notify_changes(&self, keys: &[(String, String, String)]) {
        for (tenant, group, data_id) in keys {
            self.notify_change(tenant, group, data_id);
        }
    }

    /// Remove a notifier entry (cleanup for rarely accessed configs)
    pub fn remove(&self, key: &str) {
        self.notifiers.remove(key);
    }

    /// Remove notifier entries for config keys that no longer exist in the cache.
    /// Call this periodically to prevent unbounded memory growth.
    pub fn cleanup_stale_entries(&self, cache: &super::cache::ConfigCacheService) {
        let stale_keys: Vec<String> = self
            .notifiers
            .iter()
            .filter(|entry| {
                // Parse key format: "{tenant}+{group}+{dataId}"
                let key = entry.key();
                let parts: Vec<&str> = key.splitn(3, '+').collect();
                if parts.len() == 3 {
                    cache.get_md5(parts[0], parts[1], parts[2]).is_none()
                } else {
                    true // malformed key, remove it
                }
            })
            .map(|entry| entry.key().clone())
            .collect();

        let removed = stale_keys.len();
        for key in stale_keys {
            // Only remove if no one is actively waiting (strong_count == 1 means only the map holds it)
            if let Some((_, notify)) = self.notifiers.remove(&key)
                && Arc::strong_count(&notify) > 1
            {
                // Someone is still waiting, put it back
                self.notifiers.insert(key, notify);
            }
        }
        if removed > 0 {
            tracing::debug!(
                "ConfigChangeNotifier: cleaned up {} stale entries, {} remaining",
                removed,
                self.notifiers.len()
            );
        }
    }

    /// Get current number of tracked config keys
    pub fn len(&self) -> usize {
        self.notifiers.len()
    }

    /// Check if there are no tracked keys
    pub fn is_empty(&self) -> bool {
        self.notifiers.is_empty()
    }
}

impl Default for ConfigChangeNotifier {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_build_key() {
        assert_eq!(
            ConfigChangeNotifier::build_key("public", "DEFAULT_GROUP", "app.yaml"),
            "public+DEFAULT_GROUP+app.yaml"
        );
        assert_eq!(
            ConfigChangeNotifier::build_key("", "DEFAULT_GROUP", "app.yaml"),
            "+DEFAULT_GROUP+app.yaml"
        );
    }

    #[test]
    fn test_get_or_create() {
        let notifier = ConfigChangeNotifier::new();
        let n1 = notifier.get_or_create("key1");
        let n2 = notifier.get_or_create("key1");
        // Same key should return the same Arc (same pointer)
        assert!(Arc::ptr_eq(&n1, &n2));
        assert_eq!(notifier.len(), 1);
    }

    #[test]
    fn test_notify_change_no_waiters() {
        let notifier = ConfigChangeNotifier::new();
        // Should not panic even if no one is waiting
        notifier.notify_change("public", "DEFAULT_GROUP", "app.yaml");
    }

    #[tokio::test]
    async fn test_notify_wakes_waiter() {
        let notifier = Arc::new(ConfigChangeNotifier::new());
        let key = "public+DEFAULT_GROUP+app.yaml";
        let notify = notifier.get_or_create(key);

        let notifier_clone = notifier.clone();
        let handle = tokio::spawn(async move {
            // Small delay then notify
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            notifier_clone.notify_change("public", "DEFAULT_GROUP", "app.yaml");
        });

        // Wait for notification with timeout
        let result =
            tokio::time::timeout(std::time::Duration::from_secs(1), notify.notify.notified()).await;

        assert!(result.is_ok(), "Should have been notified");
        handle.await.unwrap();
    }

    #[test]
    fn test_remove() {
        let notifier = ConfigChangeNotifier::new();
        notifier.get_or_create("key1");
        assert_eq!(notifier.len(), 1);
        notifier.remove("key1");
        assert_eq!(notifier.len(), 0);
    }

    #[test]
    fn test_notify_changes_batch() {
        let notifier = ConfigChangeNotifier::new();
        let keys = vec![
            ("public".to_string(), "G1".to_string(), "d1".to_string()),
            ("public".to_string(), "G2".to_string(), "d2".to_string()),
        ];
        // Should not panic
        notifier.notify_changes(&keys);
    }

    #[tokio::test]
    async fn test_notify_publish_broadcasts_config_key() {
        let notifier = ConfigChangeNotifier::new();
        let mut publishes = notifier.subscribe_publishes();

        notifier.notify_publish("public", "DEFAULT_GROUP", "web.yaml", "virtual-service");

        let event = tokio::time::timeout(std::time::Duration::from_secs(1), publishes.recv())
            .await
            .expect("publish event")
            .expect("broadcast value");
        assert_eq!(event.tenant, "public");
        assert_eq!(event.group, "DEFAULT_GROUP");
        assert_eq!(event.data_id, "web.yaml");
        assert_eq!(event.config_tags, "virtual-service");
    }

    #[tokio::test]
    async fn test_notify_change_does_not_broadcast_publish() {
        let notifier = ConfigChangeNotifier::new();
        let mut publishes = notifier.subscribe_publishes();

        notifier.notify_change("public", "DEFAULT_GROUP", "web.yaml");

        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(100), publishes.recv(),)
                .await
                .is_err()
        );
    }
}

#[cfg(test)]
mod generation_tests {
    use super::*;

    #[tokio::test]
    async fn notify_change_advances_generation_before_waking() {
        let notifier = Arc::new(ConfigChangeNotifier::new());
        let key = "public+DEFAULT_GROUP+app.yaml";
        let entry = notifier.get_or_create(key);
        let baseline = entry.generation();
        notifier.notify_change("public", "DEFAULT_GROUP", "app.yaml");
        assert_eq!(
            entry.generation(),
            baseline + 1,
            "generation must advance on change"
        );
    }

    #[tokio::test]
    async fn wait_any_generation_observes_change_between_check_and_wait() {
        let notifier = Arc::new(ConfigChangeNotifier::new());
        let key = "public+DEFAULT_GROUP+app.yaml";
        let entry = notifier.get_or_create(key);
        let baseline = entry.generation();
        notifier.notify_change("public", "DEFAULT_GROUP", "app.yaml");
        let waits = [batata_plugin::wait_generation::GenerationWait {
            notify: &entry.notify,
            generation: &entry.generation,
            baseline,
        }];
        assert!(
            batata_plugin::wait_generation::wait_any_generation(
                &waits,
                std::time::Duration::from_millis(50)
            )
            .await
        );
    }
}
