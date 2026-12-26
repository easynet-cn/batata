//! Consul-specific naming store — independent service data storage
//!
//! Stores Consul services in their native format (AgentService with tags,
//! weights, connect config, etc.) without converting to Batata Instance.
//!
//! Key format: "{namespace}/{service_name}/{service_id}"
//! Data format: JSON-serialized AgentService
//!
//! The namespace prefix enables Enterprise namespace isolation.
//! CE clients use "default" namespace transparently.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use bytes::Bytes;
use dashmap::DashMap;

use batata_plugin::{PluginNamingStore, PluginNamingStoreError};

use crate::model::AgentServiceRegistration;
use crate::namespace::DEFAULT_NAMESPACE;

/// Stored service entry with Consul-native data
#[derive(Debug, Clone)]
struct StoredEntry {
    data: Bytes,
    namespace: String,
    service_name: String,
    service_id: String,
}

/// Consul naming store — holds service registrations in Consul-native format
///
/// Services are stored as serialized JSON bytes, keyed by "{namespace}/{service_name}/{service_id}".
/// This avoids the Batata metadata JSON packing/unpacking overhead.
#[derive(Clone)]
pub struct ConsulNamingStore {
    /// Key: "{namespace}/{service_name}/{service_id}", Value: serialized AgentService
    entries: Arc<DashMap<String, StoredEntry>>,
    /// Secondary index: "{namespace}/{service_name}" → (service_id → data).
    /// Avoids O(all services) prefix scans on `/v1/catalog/service/{service}`
    /// and `/v1/health/service/{service}` blocking-query wakeups.
    by_service: Arc<DashMap<String, DashMap<String, Bytes>>>,
    /// Secondary index: "{namespace}/{service_id}" → primary store key.
    /// Upstream Consul keys agent services by ID alone, so ID lookups,
    /// re-registration cleanup and deregistration must be O(1).
    by_service_id: Arc<DashMap<String, String>>,
    /// Cached union of tags per "{namespace}/{service_name}" for
    /// `/v1/catalog/services` (same union semantics as upstream's tag set).
    tags_by_service: Arc<DashMap<String, Vec<String>>>,
    /// Instance health status: "ip:port" → healthy (aggregated from checks)
    health_status: Arc<DashMap<String, bool>>,
    /// Monotonically increasing revision for change detection
    revision: Arc<AtomicU64>,
}

impl ConsulNamingStore {
    /// The `new` associated function.
    pub fn new() -> Self {
        Self {
            entries: Arc::new(DashMap::new()),
            by_service: Arc::new(DashMap::new()),
            by_service_id: Arc::new(DashMap::new()),
            tags_by_service: Arc::new(DashMap::new()),
            health_status: Arc::new(DashMap::new()),
            revision: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Count total registered service instances
    pub fn service_count(&self) -> usize {
        self.entries.len()
    }

    /// Build health key from ip and port
    fn health_key(ip: &str, port: i32) -> String {
        format!("{ip}:{port}")
    }

    /// Get health status for an instance
    pub fn is_healthy(&self, ip: &str, port: i32) -> bool {
        self.health_status
            .get(&Self::health_key(ip, port))
            .map(|v| *v)
            .unwrap_or(true) // Default: healthy
    }

    /// Update health status for an instance
    pub fn update_health(&self, ip: &str, port: i32, healthy: bool) {
        self.health_status
            .insert(Self::health_key(ip, port), healthy);
        self.bump_revision();
    }

    /// Update health status for an instance, reporting whether it changed.
    ///
    /// Same write as [`Self::update_health`], but returns `false` when the new
    /// value equals the stored one. Callers that wake blocking queries must use
    /// this: bumping the catalog index on an unchanged value wakes every
    /// long-poll watcher for nothing.
    pub fn update_health_if_changed(&self, ip: &str, port: i32, healthy: bool) -> bool {
        let changed = match self
            .health_status
            .insert(Self::health_key(ip, port), healthy)
        {
            Some(previous) => previous != healthy,
            None => true,
        };
        if changed {
            self.bump_revision();
        }
        changed
    }

    /// Build a key from namespace, service name and service ID.
    /// Uses "default" namespace if ns is empty.
    pub fn build_key(ns: &str, service_name: &str, service_id: &str) -> String {
        let ns = if ns.is_empty() { DEFAULT_NAMESPACE } else { ns };
        format!("{ns}/{service_name}/{service_id}")
    }

    /// Get all entries for a service name within a namespace.
    ///
    /// If `service_name` is empty, returns all entries in the namespace
    /// (used by the all-services health stream endpoint).
    pub fn get_service_entries(&self, ns: &str, service_name: &str) -> Vec<Bytes> {
        let ns = if ns.is_empty() { DEFAULT_NAMESPACE } else { ns };
        if service_name.is_empty() {
            let prefix = format!("{ns}/");
            return self
                .entries
                .iter()
                .filter(|e| e.key().starts_with(&prefix))
                .map(|e| e.value().data.clone())
                .collect();
        }
        match self
            .by_service
            .get(&Self::service_index_key(ns, service_name))
        {
            Some(map) => map.iter().map(|e| e.value().clone()).collect(),
            None => Vec::new(),
        }
    }

    /// Get all known namespaces
    pub fn all_namespaces(&self) -> Vec<String> {
        let mut namespaces: std::collections::HashSet<String> = std::collections::HashSet::new();
        for entry in self.entries.iter() {
            namespaces.insert(entry.value().namespace.clone());
        }
        namespaces.into_iter().collect()
    }

    /// Get all unique service names within a namespace
    pub fn service_names(&self, ns: &str) -> Vec<String> {
        let ns = if ns.is_empty() { DEFAULT_NAMESPACE } else { ns };
        let prefix = format!("{ns}/");
        let mut result: Vec<String> = self
            .by_service
            .iter()
            .filter(|e| e.key().starts_with(&prefix))
            .map(|e| e.key()[prefix.len()..].to_string())
            .collect();
        result.sort();
        result
    }

    /// Get service names with their tags within a namespace
    pub fn service_names_with_tags(
        &self,
        ns: &str,
    ) -> std::collections::HashMap<String, Vec<String>> {
        let ns = if ns.is_empty() { DEFAULT_NAMESPACE } else { ns };
        let prefix = format!("{ns}/");
        self.tags_by_service
            .iter()
            .filter(|e| e.key().starts_with(&prefix))
            .map(|e| (e.key()[prefix.len()..].to_string(), e.value().clone()))
            .collect()
    }

    /// Get an entry by service_id within a namespace (O(1) index lookup)
    pub fn get_by_service_id(&self, ns: &str, service_id: &str) -> Option<Bytes> {
        let ns = if ns.is_empty() { DEFAULT_NAMESPACE } else { ns };
        let key = self
            .by_service_id
            .get(&Self::service_id_index_key(ns, service_id))?;
        self.entries
            .get(key.value())
            .map(|e| e.value().data.clone())
    }

    /// Get an entry by service_id across all namespaces.
    ///
    /// Service IDs are expected to be unique within a datacenter. Used by the
    /// xDS sync bridge to resolve an Envoy node ID (which equals the proxy
    /// service ID) to its registration, without knowing the namespace.
    pub fn get_by_service_id_any_ns(&self, service_id: &str) -> Option<Bytes> {
        let suffix = format!("/{service_id}");
        let key = self
            .by_service_id
            .iter()
            .find(|e| e.key().ends_with(&suffix))
            .map(|e| e.value().clone())?;
        self.entries.get(&key).map(|e| e.value().data.clone())
    }

    /// Find the store key for a service_id within a namespace (without removing)
    pub fn find_key_by_service_id(&self, ns: &str, service_id: &str) -> Option<String> {
        let ns = if ns.is_empty() { DEFAULT_NAMESPACE } else { ns };
        self.by_service_id
            .get(&Self::service_id_index_key(ns, service_id))
            .map(|e| e.value().clone())
    }

    /// Remove by service_id within a namespace
    pub fn remove_by_service_id(&self, ns: &str, service_id: &str) -> bool {
        let ns = if ns.is_empty() { DEFAULT_NAMESPACE } else { ns };
        let Some((_, key)) = self
            .by_service_id
            .remove(&Self::service_id_index_key(ns, service_id))
        else {
            return false;
        };
        if let Some((_, entry)) = self.entries.remove(&key) {
            self.index_remove(
                &key,
                &entry.namespace,
                &entry.service_name,
                &entry.service_id,
            );
            self.revision.fetch_add(1, Ordering::Relaxed);
            true
        } else {
            false
        }
    }

    /// Store an entry, replacing any previous entry that shares the same
    /// (namespace, service_id) but lives under a different key.
    ///
    /// Upstream Consul keys agent services by ID alone (`local/state.go`:
    /// `l.services[id] = ...`), so re-registering a service ID under a new
    /// *name* replaces the old entry instead of adding a second one. Here the
    /// key embeds the service name, so without this cleanup a rename leaves a
    /// ghost under the old name that keeps showing up in
    /// `/v1/catalog/services`, `/v1/catalog/service/<old>` and the health
    /// endpoints.
    ///
    /// Returns the stale key that was removed, if any. Callers replicating
    /// through Raft must forward a `CatalogDeregister` for it, otherwise the
    /// followers keep the ghost.
    pub fn upsert_by_service_id(
        &self,
        ns: &str,
        key: &str,
        service_id: &str,
        data: Bytes,
    ) -> Option<String> {
        let ns = if ns.is_empty() { DEFAULT_NAMESPACE } else { ns };
        let (namespace, service_name, parsed_id) = match Self::parse_key(key) {
            Some(parsed) if parsed.0 == ns && parsed.2 == service_id => parsed,
            _ => return None,
        };

        let stale = self
            .by_service_id
            .insert(Self::service_id_index_key(ns, service_id), key.to_string());
        let stale = stale.filter(|old_key| old_key != key);
        if let Some(ref stale_key) = stale
            && let Some((_, old_entry)) = self.entries.remove(stale_key)
        {
            self.index_remove(
                stale_key,
                &old_entry.namespace,
                &old_entry.service_name,
                &old_entry.service_id,
            );
        }

        self.entries.insert(
            key.to_string(),
            StoredEntry {
                data: data.clone(),
                namespace: namespace.clone(),
                service_name: service_name.clone(),
                service_id: parsed_id.clone(),
            },
        );
        self.index_insert(key, data, &namespace, &service_name, &parsed_id);
        self.bump_revision();
        stale
    }

    fn service_index_key(ns: &str, service: &str) -> String {
        format!("{ns}/{service}")
    }

    fn service_id_index_key(ns: &str, service_id: &str) -> String {
        format!("{ns}/{service_id}")
    }

    fn index_insert(&self, key: &str, data: Bytes, ns: &str, service_name: &str, service_id: &str) {
        let svc_key = Self::service_index_key(ns, service_name);
        let _ = key;
        let _ = ns;
        self.by_service
            .entry(svc_key.clone())
            .or_default()
            .insert(service_id.to_string(), data);
        self.recompute_tags(&svc_key);
    }

    fn index_remove(&self, key: &str, ns: &str, service_name: &str, service_id: &str) {
        let svc_key = Self::service_index_key(ns, service_name);
        let empty = match self.by_service.get(&svc_key) {
            Some(map) => {
                map.remove(service_id);
                map.is_empty()
            }
            None => true,
        };
        if empty {
            self.by_service.remove(&svc_key);
            self.tags_by_service.remove(&svc_key);
        } else {
            self.recompute_tags(&svc_key);
        }
        let id_key = Self::service_id_index_key(ns, service_id);
        if self
            .by_service_id
            .get(&id_key)
            .is_some_and(|e| e.value() == key)
        {
            self.by_service_id.remove(&id_key);
        }
    }

    /// Recompute the tag union for one service from its own instances only.
    fn recompute_tags(&self, svc_key: &str) {
        let Some(map) = self.by_service.get(svc_key) else {
            self.tags_by_service.remove(svc_key);
            return;
        };
        let mut tags: Vec<String> = Vec::new();
        for entry in map.iter() {
            if let Ok(reg) = serde_json::from_slice::<AgentServiceRegistration>(entry.value()) {
                if let Some(ref reg_tags) = reg.tags {
                    for tag in reg_tags {
                        if !tags.contains(tag) {
                            tags.push(tag.clone());
                        }
                    }
                }
            }
        }
        drop(map);
        // An instance with no tags still contributes a service entry to
        // `/v1/catalog/services` (with an empty tag array), matching upstream.
        self.tags_by_service.insert(svc_key.to_string(), tags);
    }

    /// Scan all entries in a namespace (for internal/metrics)
    pub fn scan_ns(&self, ns: &str) -> Vec<(String, Bytes)> {
        let ns = if ns.is_empty() { DEFAULT_NAMESPACE } else { ns };
        self.entries
            .iter()
            .filter(|e| e.value().namespace == ns)
            .map(|e| (e.key().clone(), e.value().data.clone()))
            .collect()
    }

    fn bump_revision(&self) {
        self.revision.fetch_add(1, Ordering::Relaxed);
    }

    /// Get the current revision number (monotonically increasing).
    ///
    /// Used by the xDS sync bridge to detect naming store changes.
    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::Relaxed)
    }

    /// Parse key into (namespace, service_name, service_id)
    fn parse_key(key: &str) -> Option<(String, String, String)> {
        let mut parts = key.splitn(3, '/');
        let ns = parts.next()?.to_string();
        let svc = parts.next()?.to_string();
        let id = parts.next()?.to_string();
        Some((ns, svc, id))
    }
}

impl Default for ConsulNamingStore {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait::async_trait]
impl PluginNamingStore for ConsulNamingStore {
    fn plugin_id(&self) -> &str {
        "consul"
    }

    fn register(&self, key: &str, data: Bytes) -> Result<(), PluginNamingStoreError> {
        let (namespace, service_name, service_id) = Self::parse_key(key)
            .ok_or_else(|| PluginNamingStoreError::Storage(format!("Invalid key format: {key}")))?;

        if let Some(old) = self.entries.insert(
            key.to_string(),
            StoredEntry {
                data: data.clone(),
                namespace: namespace.clone(),
                service_name: service_name.clone(),
                service_id: service_id.clone(),
            },
        ) {
            self.index_remove(key, &old.namespace, &old.service_name, &old.service_id);
        }
        self.by_service_id.insert(
            Self::service_id_index_key(&namespace, &service_id),
            key.to_string(),
        );
        self.index_insert(key, data, &namespace, &service_name, &service_id);
        self.bump_revision();
        Ok(())
    }

    fn deregister(&self, key: &str) -> Result<(), PluginNamingStoreError> {
        if let Some((_, old)) = self.entries.remove(key) {
            self.index_remove(key, &old.namespace, &old.service_name, &old.service_id);
            self.bump_revision();
        }
        Ok(())
    }

    fn get(&self, key: &str) -> Option<Bytes> {
        self.entries.get(key).map(|e| e.value().data.clone())
    }

    fn scan(&self, prefix: &str) -> Vec<(String, Bytes)> {
        self.entries
            .iter()
            .filter(|e| e.key().starts_with(prefix))
            .map(|e| (e.key().clone(), e.value().data.clone()))
            .collect()
    }

    fn keys(&self) -> Vec<String> {
        self.entries.iter().map(|e| e.key().clone()).collect()
    }

    fn len(&self) -> usize {
        self.entries.len()
    }

    async fn snapshot(&self) -> Bytes {
        let all: Vec<(String, Vec<u8>)> = self
            .entries
            .iter()
            .map(|e| (e.key().clone(), e.value().data.to_vec()))
            .collect();
        Bytes::from(serde_json::to_vec(&all).unwrap_or_default())
    }

    async fn restore(&self, data: &[u8]) -> Result<(), PluginNamingStoreError> {
        let entries: Vec<(String, Vec<u8>)> = serde_json::from_slice(data)
            .map_err(|e| PluginNamingStoreError::Serialization(e.to_string()))?;

        self.entries.clear();
        self.by_service.clear();
        self.by_service_id.clear();
        self.tags_by_service.clear();
        for (key, value) in entries {
            if let Some((ns, svc, id)) = Self::parse_key(&key) {
                let data = Bytes::from(value);
                self.entries.insert(
                    key.clone(),
                    StoredEntry {
                        data: data.clone(),
                        namespace: ns.clone(),
                        service_name: svc.clone(),
                        service_id: id.clone(),
                    },
                );
                self.by_service_id
                    .insert(Self::service_id_index_key(&ns, &id), key.clone());
                self.index_insert(&key, data, &ns, &svc, &id);
            }
        }
        self.bump_revision();
        Ok(())
    }

    fn revision(&self) -> u64 {
        self.revision.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_registration(name: &str, id: &str) -> Bytes {
        let reg = serde_json::json!({
            "Name": name,
            "ID": id,
            "Port": 8080,
            "Address": "10.0.0.1",
            "Tags": ["web", "v1"],
            "Meta": {"version": "1.0"}
        });
        Bytes::from(serde_json::to_vec(&reg).unwrap())
    }

    #[test]
    fn test_register_and_get() {
        let store = ConsulNamingStore::new();
        let key = ConsulNamingStore::build_key("default", "web-api", "web-api-1");
        let data = sample_registration("web-api", "web-api-1");

        store.register(&key, data.clone()).unwrap();

        let result = store.get(&key);
        assert!(result.is_some());
        assert_eq!(result.unwrap(), data);
        assert_eq!(store.len(), 1);
        assert_eq!(store.revision(), 1);
    }

    #[test]
    fn test_deregister() {
        let store = ConsulNamingStore::new();
        let key = ConsulNamingStore::build_key("default", "web-api", "web-api-1");
        store
            .register(&key, sample_registration("web-api", "web-api-1"))
            .unwrap();

        store.deregister(&key).unwrap();
        assert_eq!(store.len(), 0);
        assert!(store.get(&key).is_none());
    }

    #[test]
    fn test_scan_by_service() {
        let store = ConsulNamingStore::new();
        store
            .register(
                &ConsulNamingStore::build_key("default", "web-api", "web-api-1"),
                sample_registration("web-api", "web-api-1"),
            )
            .unwrap();
        store
            .register(
                &ConsulNamingStore::build_key("default", "web-api", "web-api-2"),
                sample_registration("web-api", "web-api-2"),
            )
            .unwrap();
        store
            .register(
                &ConsulNamingStore::build_key("default", "db", "db-1"),
                sample_registration("db", "db-1"),
            )
            .unwrap();

        let web_entries = store.get_service_entries("default", "web-api");
        assert_eq!(web_entries.len(), 2);

        let db_entries = store.get_service_entries("default", "db");
        assert_eq!(db_entries.len(), 1);
    }

    #[test]
    fn test_service_names() {
        let store = ConsulNamingStore::new();
        store
            .register(
                &ConsulNamingStore::build_key("default", "web-api", "web-api-1"),
                sample_registration("web-api", "web-api-1"),
            )
            .unwrap();
        store
            .register(
                &ConsulNamingStore::build_key("default", "db", "db-1"),
                sample_registration("db", "db-1"),
            )
            .unwrap();

        let names = store.service_names("default");
        assert_eq!(names, vec!["db", "web-api"]);
    }

    #[test]
    fn test_namespace_isolation() {
        let store = ConsulNamingStore::new();
        store
            .register(
                &ConsulNamingStore::build_key("default", "web", "web-1"),
                sample_registration("web", "web-1"),
            )
            .unwrap();
        store
            .register(
                &ConsulNamingStore::build_key("staging", "web", "web-2"),
                sample_registration("web", "web-2"),
            )
            .unwrap();

        // Each namespace sees only its own services
        let default_entries = store.get_service_entries("default", "web");
        assert_eq!(default_entries.len(), 1);

        let staging_entries = store.get_service_entries("staging", "web");
        assert_eq!(staging_entries.len(), 1);

        // service_names is namespace-scoped
        assert_eq!(store.service_names("default"), vec!["web"]);
        assert_eq!(store.service_names("staging"), vec!["web"]);

        // get_by_service_id is namespace-scoped
        assert!(store.get_by_service_id("default", "web-1").is_some());
        assert!(store.get_by_service_id("default", "web-2").is_none());
        assert!(store.get_by_service_id("staging", "web-2").is_some());
        assert!(store.get_by_service_id("staging", "web-1").is_none());

        // remove is namespace-scoped
        assert!(store.remove_by_service_id("default", "web-1"));
        assert_eq!(store.len(), 1); // staging's web-2 still exists
    }

    #[test]
    fn test_get_by_service_id() {
        let store = ConsulNamingStore::new();
        let data = sample_registration("web-api", "web-api-1");
        store
            .register(
                &ConsulNamingStore::build_key("default", "web-api", "web-api-1"),
                data.clone(),
            )
            .unwrap();

        let result = store.get_by_service_id("default", "web-api-1");
        assert!(result.is_some());
        assert_eq!(result.unwrap(), data);

        assert!(store.get_by_service_id("default", "nonexistent").is_none());
    }

    #[test]
    fn test_remove_by_service_id() {
        let store = ConsulNamingStore::new();
        store
            .register(
                &ConsulNamingStore::build_key("default", "web-api", "web-api-1"),
                sample_registration("web-api", "web-api-1"),
            )
            .unwrap();

        assert!(store.remove_by_service_id("default", "web-api-1"));
        assert_eq!(store.len(), 0);
        assert!(!store.remove_by_service_id("default", "nonexistent"));
    }

    #[tokio::test]
    async fn test_snapshot_and_restore() {
        let store = ConsulNamingStore::new();
        store
            .register(
                &ConsulNamingStore::build_key("default", "web-api", "web-api-1"),
                sample_registration("web-api", "web-api-1"),
            )
            .unwrap();
        store
            .register(
                &ConsulNamingStore::build_key("default", "db", "db-1"),
                sample_registration("db", "db-1"),
            )
            .unwrap();

        let snapshot = store.snapshot().await;

        let store2 = ConsulNamingStore::new();
        store2.restore(&snapshot).await.unwrap();

        assert_eq!(store2.len(), 2);
        assert!(store2.get_by_service_id("default", "web-api-1").is_some());
        assert!(store2.get_by_service_id("default", "db-1").is_some());
    }

    #[test]
    fn test_service_names_with_tags() {
        let store = ConsulNamingStore::new();
        store
            .register(
                &ConsulNamingStore::build_key("default", "web-api", "web-api-1"),
                sample_registration("web-api", "web-api-1"),
            )
            .unwrap();

        let names_tags = store.service_names_with_tags("default");
        assert_eq!(names_tags.len(), 1);
        let tags = names_tags.get("web-api").unwrap();
        assert!(tags.contains(&"web".to_string()));
        assert!(tags.contains(&"v1".to_string()));
    }

    #[test]
    fn test_empty_namespace_defaults_to_default() {
        let key = ConsulNamingStore::build_key("", "web", "web-1");
        assert!(key.starts_with("default/"));
    }

    #[test]
    fn test_upsert_by_service_id_replaces_renamed_entry() {
        let store = ConsulNamingStore::new();
        let old_key = ConsulNamingStore::build_key("default", "web", "svc-1");
        store
            .register(&old_key, sample_registration("web", "svc-1"))
            .unwrap();

        // Same service ID, new service name: the old entry must disappear.
        let new_key = ConsulNamingStore::build_key("default", "api", "svc-1");
        let stale = store.upsert_by_service_id(
            "default",
            &new_key,
            "svc-1",
            sample_registration("api", "svc-1"),
        );

        assert_eq!(stale.as_deref(), Some(old_key.as_str()));
        assert_eq!(store.len(), 1, "the renamed service must not duplicate");
        assert!(store.get_service_entries("default", "web").is_empty());
        assert_eq!(store.get_service_entries("default", "api").len(), 1);
        assert!(store.get_by_service_id("default", "svc-1").is_some());
    }

    #[test]
    fn test_upsert_by_service_id_returns_none_when_key_is_stable() {
        let store = ConsulNamingStore::new();
        let key = ConsulNamingStore::build_key("default", "web", "svc-1");
        store
            .register(&key, sample_registration("web", "svc-1"))
            .unwrap();

        // Re-registering under the same key (same name, same ID) is a plain
        // overwrite — nothing stale to clean up.
        let stale = store.upsert_by_service_id(
            "default",
            &key,
            "svc-1",
            sample_registration("web", "svc-1"),
        );
        assert!(stale.is_none());
        assert_eq!(store.len(), 1);
    }

    #[test]
    fn test_upsert_by_service_id_is_namespace_scoped() {
        let store = ConsulNamingStore::new();
        store
            .register(
                &ConsulNamingStore::build_key("default", "web", "svc-1"),
                sample_registration("web", "svc-1"),
            )
            .unwrap();

        // Same service ID in a different namespace is a different service.
        let staging_key = ConsulNamingStore::build_key("staging", "api", "svc-1");
        let stale = store.upsert_by_service_id(
            "staging",
            &staging_key,
            "svc-1",
            sample_registration("api", "svc-1"),
        );

        assert!(stale.is_none());
        assert_eq!(store.len(), 2);
        assert_eq!(store.get_service_entries("default", "web").len(), 1);
        assert_eq!(store.get_service_entries("staging", "api").len(), 1);
    }

    #[test]
    fn test_index_invariants_across_rename_and_deregister() {
        let store = ConsulNamingStore::new();
        let old_key = ConsulNamingStore::build_key("default", "old-svc", "svc-1");
        assert!(
            store
                .upsert_by_service_id(
                    "default",
                    &old_key,
                    "svc-1",
                    sample_registration("old-svc", "svc-1")
                )
                .is_none()
        );
        assert_eq!(store.service_names("default"), vec!["old-svc"]);
        assert!(
            store
                .service_names_with_tags("default")
                .contains_key("old-svc")
        );

        let new_key = ConsulNamingStore::build_key("default", "new-svc", "svc-1");
        assert_eq!(
            store
                .upsert_by_service_id(
                    "default",
                    &new_key,
                    "svc-1",
                    sample_registration("new-svc", "svc-1")
                )
                .as_deref(),
            Some(old_key.as_str())
        );
        assert_eq!(store.service_names("default"), vec!["new-svc"]);
        assert!(store.get_service_entries("default", "old-svc").is_empty());
        assert_eq!(store.get_service_entries("default", "new-svc").len(), 1);
        assert_eq!(
            store.get_by_service_id("default", "svc-1"),
            Some(sample_registration("new-svc", "svc-1"))
        );
        let tags = store.service_names_with_tags("default");
        assert!(!tags.contains_key("old-svc"));
        assert!(tags.contains_key("new-svc"));

        assert!(store.remove_by_service_id("default", "svc-1"));
        assert_eq!(store.len(), 0);
        assert!(store.service_names("default").is_empty());
        assert!(store.service_names_with_tags("default").is_empty());
        assert!(store.find_key_by_service_id("default", "svc-1").is_none());
    }

    #[test]
    fn test_index_stays_consistent_at_scale() {
        let store = ConsulNamingStore::new();
        let n = 2000;
        for i in 0..n {
            let name = format!("svc-{i:05}");
            let id = format!("id-{i:05}");
            let key = ConsulNamingStore::build_key("default", &name, &id);
            store
                .register(&key, sample_registration(&name, &id))
                .unwrap();
        }
        assert_eq!(store.len(), n);
        assert_eq!(store.service_names("default").len(), n);
        assert_eq!(store.service_names_with_tags("default").len(), n);
        for i in (0..n).step_by(200) {
            let name = format!("svc-{i:05}");
            let id = format!("id-{i:05}");
            assert_eq!(store.get_service_entries("default", &name).len(), 1);
            assert_eq!(
                store.get_by_service_id("default", &id),
                Some(sample_registration(&name, &id))
            );
            assert_eq!(
                store.find_key_by_service_id("default", &id),
                Some(ConsulNamingStore::build_key("default", &name, &id))
            );
            assert!(store.remove_by_service_id("default", &id));
        }
        assert_eq!(store.len(), n - 10);
        assert_eq!(store.service_names("default").len(), n - 10);
        assert_eq!(store.service_names_with_tags("default").len(), n - 10);
    }

    #[test]
    fn test_find_key_by_service_id() {
        let store = ConsulNamingStore::new();
        let key = ConsulNamingStore::build_key("default", "web", "web-1");
        let data = br#"{"name":"web","id":"web-1"}"#;
        store.register(&key, bytes::Bytes::from(&data[..])).unwrap();

        // Should find the key
        let found = store.find_key_by_service_id("default", "web-1");
        assert!(found.is_some());
        assert_eq!(found.unwrap(), key);

        // Should not find non-existent service
        let not_found = store.find_key_by_service_id("default", "web-99");
        assert!(not_found.is_none());

        // Should not find in wrong namespace
        let wrong_ns = store.find_key_by_service_id("other", "web-1");
        assert!(wrong_ns.is_none());
    }
}
