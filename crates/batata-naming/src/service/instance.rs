//! Instance CRUD operations: register, deregister, query, heartbeat, health

use batata_common::datetime::DateTimeExt;
use std::{
    cmp::Reverse,
    collections::{BinaryHeap, HashMap},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use crate::model::{Instance, Service};

use super::{
    DeleteServiceError, NamingService, build_instance_key, build_instance_key_parts,
    build_service_key, parse_service_key,
};

/// Metadata key marking an instance as a replica received via distro sync.
///
/// Instances registered by a client connected to *this* node never carry it.
/// The marker is what lets `NamingInstanceDistroHandler::get_data` publish only
/// the instances this node owns — see the Nacos `isResponsibleClient` comment
/// there for why that gate exists.
pub(crate) const DISTRO_REMOTE_MARKER: &str = "_distro_remote";

/// Metadata key recording which node published a replica.
///
/// Only ever set together with [`DISTRO_REMOTE_MARKER`]. It is the scope used
/// to garbage-collect replicas: a sync from node X may only delete instances
/// tagged as coming from node X.
pub(crate) const DISTRO_SOURCE_MARKER: &str = "_distro_source";

/// True when `instance` is a distro replica rather than a locally registered one.
pub(crate) fn is_distro_replica(instance: &Instance) -> bool {
    instance
        .metadata
        .get(DISTRO_REMOTE_MARKER)
        .map(|v| v == "true")
        .unwrap_or(false)
}

/// A copy of `instance` with the distro bookkeeping keys removed.
///
/// The markers live in `metadata` because that is the only per-instance slot
/// that travels with the value, but they are storage concerns: nothing outside
/// this crate knows they exist, and Nacos has no equivalent. Two things go
/// wrong if they are handed out:
///
/// - every read on a node that holds replicas reports metadata the client never
///   set, so three nodes answer the same query differently;
/// - an SDK that echoes the metadata back on its next registration would mark
///   its own instance as a replica, and the ownership gate in
///   `NamingInstanceDistroHandler::get_data` would then never publish it —
///   making the instance invisible to the rest of the cluster.
///
/// Returns `Arc::clone` untouched when there is nothing to strip, so the
/// zero-copy read path stays zero-copy for instances this node owns.
pub(crate) fn public_instance(instance: &Arc<Instance>) -> Arc<Instance> {
    if !instance.metadata.contains_key(DISTRO_REMOTE_MARKER)
        && !instance.metadata.contains_key(DISTRO_SOURCE_MARKER)
    {
        return Arc::clone(instance);
    }
    let mut clean = Instance::clone(instance);
    clean.metadata.remove(DISTRO_REMOTE_MARKER);
    clean.metadata.remove(DISTRO_SOURCE_MARKER);
    Arc::new(clean)
}

/// Partial update payload — the `PATCH` counterpart to a full `PUT` update.
///
/// `None` means "leave the stored value alone". This is the whole point of the
/// distinction: a `PUT` rebuilds the instance from defaults and therefore
/// drops any metadata key the caller did not repeat, while a `PATCH` keeps
/// them.
#[derive(Clone, Debug, Default)]
pub struct InstancePatch {
    /// The `weight` value.
    pub weight: Option<f64>,
    /// The `healthy` value.
    pub healthy: Option<bool>,
    /// The `enabled` value.
    pub enabled: Option<bool>,
    /// The `ephemeral` value.
    pub ephemeral: Option<bool>,
    /// Metadata entries to merge (add or overwrite) into the stored map.
    pub metadata: Option<HashMap<String, String>>,
}

/// Applies `patch` to `existing` in place.
///
/// Fields left as `None` keep their stored value; `metadata` entries are
/// merged key-by-key, so previously stored keys survive unless the patch
/// carries the same key. Mirrors `PATCH /nacos/v2/ns/instance`.
pub fn apply_instance_patch(existing: &mut Instance, patch: InstancePatch) {
    if let Some(weight) = patch.weight {
        existing.weight = weight;
    }
    if let Some(healthy) = patch.healthy {
        existing.healthy = healthy;
    }
    if let Some(enabled) = patch.enabled {
        existing.enabled = enabled;
    }
    if let Some(ephemeral) = patch.ephemeral {
        existing.ephemeral = ephemeral;
    }
    if let Some(metadata) = patch.metadata {
        for (k, v) in metadata {
            existing.metadata.insert(k, v);
        }
    }
}

impl NamingService {
    /// Lookup a single instance by its storage key (`ip#port#cluster`).
    /// Returns a clone of the stored instance, or `None` if not found.
    ///
    /// Used by the Raft apply-back hook's `on_update` to load the current
    /// value so partial updates can merge correctly instead of overwriting
    /// unspecified fields with defaults.
    pub fn get_instance_by_key(
        &self,
        namespace: &str,
        group_name: &str,
        service_name: &str,
        instance_key: &str,
    ) -> Option<Instance> {
        let service_key = build_service_key(namespace, group_name, service_name);
        let instances = self.services.get(&service_key)?;
        instances.get(instance_key).map(|e| (**e.value()).clone())
    }

    /// Service-level ephemeral flag, or `None` when the service has not been
    /// created by a client write yet.
    ///
    /// Equivalent of Nacos `ServiceManager.getSingletonIfExist(...)`.
    /// `.map(Service::isEphemeral)`.
    pub fn service_ephemeral(
        &self,
        namespace: &str,
        group_name: &str,
        service_name: &str,
    ) -> Option<bool> {
        let service_key = build_service_key(namespace, group_name, service_name);
        self.service_ephemeral.get(&service_key).map(|v| *v)
    }

    /// Resolve — and on first sighting, fix — the service-level ephemeral flag.
    ///
    /// Equivalent of Nacos `ServiceManager.getSingleton(service)` followed by
    /// `Service#isEphemeral()`. Because `Service.equals()` ignores `ephemeral`,
    /// the first caller wins: `Service.newService(..., ephemeral)` seeds the
    /// singleton and every later registration for the same
    /// (namespace, group, name) gets that original flag back, never its own.
    ///
    /// Returns the flag the caller must obey.
    pub fn resolve_service_ephemeral(
        &self,
        namespace: &str,
        group_name: &str,
        service_name: &str,
        ephemeral: bool,
    ) -> bool {
        let service_key = build_service_key(namespace, group_name, service_name);
        *self
            .service_ephemeral
            .entry(service_key)
            .or_insert(ephemeral)
    }

    /// Drop the resolved flag so the next registration can fix it again.
    ///
    /// Equivalent of Nacos `ServiceManager.removeSingleton(service)`, which
    /// `ServiceOperatorV2Impl#delete` and `EmptyServiceAutoCleanerV2` call when
    /// a service goes away.
    pub fn forget_service_ephemeral(&self, namespace: &str, group_name: &str, service_name: &str) {
        let service_key = build_service_key(namespace, group_name, service_name);
        self.service_ephemeral.remove(&service_key);
    }

    /// Register a service instance
    pub fn register_instance(
        &self,
        namespace: &str,
        group_name: &str,
        service_name: &str,
        mut instance: Instance,
    ) -> bool {
        let service_key = build_service_key(namespace, group_name, service_name);

        // Normalize defaults BEFORE building instance key for consistent storage
        instance.weight = batata_api::naming::model::clamp_weight(instance.weight);
        if instance.cluster_name.is_empty() {
            instance.cluster_name = "DEFAULT".to_string();
        }
        instance.service_name = service_name.to_string();
        let instance_ephemeral = instance.ephemeral;

        let instance_key = build_instance_key(&instance);

        // Get or create service entry
        let instances = self.services.entry(service_key.clone()).or_default();
        instances.insert(instance_key, Arc::new(instance));

        // Auto-create ServiceMetadata if it doesn't exist yet. The
        // service-level ephemeral flag is captured once, at creation, so the
        // published metadata reports how the service was actually first
        // registered instead of always exposing the `bool` default (`false`,
        // which would read as "persistent" for an ephemeral service).
        if !self.service_metadata.contains_key(&service_key) {
            let mut metadata = super::ServiceMetadata::default();
            metadata.ephemeral = self
                .service_ephemeral
                .get(&service_key)
                .map(|flag| *flag)
                .unwrap_or(instance_ephemeral);
            self.service_metadata.insert(service_key.clone(), metadata);
        }

        // Update service name index and revision
        self.index_service_name(&service_key);
        self.increment_service_revision(&service_key);
        self.increment_distro_version(&service_key);
        self.update_empty_state(&service_key, instances.is_empty());
        true
    }

    /// Deregister a service instance
    pub fn deregister_instance(
        &self,
        namespace: &str,
        group_name: &str,
        service_name: &str,
        instance: &Instance,
    ) -> bool {
        let service_key = build_service_key(namespace, group_name, service_name);

        // If cluster_name is empty, try "DEFAULT" (the default cluster name)
        let instance_key = if instance.cluster_name.is_empty() {
            format!("{}#{}#DEFAULT", instance.ip, instance.port)
        } else {
            build_instance_key(instance)
        };

        if let Some(instances) = self.services.get(&service_key) {
            if instances.remove(&instance_key).is_some() {
                self.increment_service_revision(&service_key);
                self.increment_distro_version(&service_key);
            }
            self.update_empty_state(&service_key, instances.is_empty());
            // Return true for idempotency — deregistering a non-existent instance
            // is OK (Nacos SDK expects this during cleanup)
            return true;
        }
        // Service not found — still return true for idempotency
        true
    }

    /// Get all instances for a service.
    ///
    /// Returns owned `Instance` values. Each instance is deep-cloned from the
    /// shared `Arc<Instance>` storage, including a full copy of the
    /// `metadata: HashMap<String, String>` — typically the dominant cost for
    /// services with 100+ instances.
    ///
    /// **Prefer `get_instances_snapshot`** for hot read paths where callers
    /// only need to read instance fields (not take ownership). The snapshot
    /// variant returns `Vec<Arc<Instance>>`, avoiding N deep clones.
    pub fn get_instances(
        &self,
        namespace: &str,
        group_name: &str,
        service_name: &str,
        cluster: &str,
        healthy_only: bool,
    ) -> Vec<Instance> {
        self.get_instances_snapshot(namespace, group_name, service_name, cluster, healthy_only)
            .into_iter()
            .map(|arc| (*arc).clone())
            .collect()
    }

    /// Zero-copy snapshot of instances for a service: returns `Vec<Arc<Instance>>`.
    ///
    /// Each element is a cheap pointer clone — no `Instance::clone()`, no
    /// `HashMap::clone()` on metadata. Callers that only read fields should
    /// use this method.
    ///
    /// Shard lock is held only while cloning the `Arc` pointers (not while
    /// filtering), matching the existing `get_instances` pattern.
    ///
    /// Distro bookkeeping keys are stripped on the way out — see
    /// [`public_instance`]. Callers that need to see ownership markers (the
    /// distro publisher, and update paths that clone-then-re-register) must use
    /// [`NamingService::get_instances_snapshot_raw`] instead: writing a
    /// stripped value back would silently turn a replica into a locally owned
    /// instance.
    pub fn get_instances_snapshot(
        &self,
        namespace: &str,
        group_name: &str,
        service_name: &str,
        cluster: &str,
        healthy_only: bool,
    ) -> Vec<Arc<Instance>> {
        self.get_instances_snapshot_raw(namespace, group_name, service_name, cluster, healthy_only)
            .into_iter()
            .map(|arc| public_instance(&arc))
            .collect()
    }

    /// [`NamingService::get_instances_snapshot`] without the marker stripping.
    ///
    /// Only for code that inspects or rewrites storage: the distro publisher's
    /// ownership gate, and handlers that merge a patch into the stored value and
    /// register it again. Everything that answers a query must use the public
    /// variant.
    pub fn get_instances_snapshot_raw(
        &self,
        namespace: &str,
        group_name: &str,
        service_name: &str,
        cluster: &str,
        healthy_only: bool,
    ) -> Vec<Arc<Instance>> {
        let service_key = build_service_key(namespace, group_name, service_name);

        let snapshot: Vec<Arc<Instance>> = match self.services.get(&service_key) {
            Some(instances) => instances.iter().map(|e| Arc::clone(e.value())).collect(),
            None => return Vec::new(),
        };

        snapshot
            .into_iter()
            .filter(|inst| {
                let cluster_match = cluster.is_empty()
                    || cluster == "*"
                    || cluster.split(',').any(|c| c.trim() == inst.cluster_name);
                let health_match = !healthy_only || inst.healthy;
                cluster_match && health_match
            })
            .collect()
    }

    /// Get service info with instances
    ///
    /// This method implements protection threshold logic:
    /// - If healthy_ratio < protect_threshold, return ALL instances (including unhealthy)
    /// - This prevents cascading failures when too many instances become unhealthy
    pub fn get_service(
        &self,
        namespace: &str,
        group_name: &str,
        service_name: &str,
        cluster: &str,
        healthy_only: bool,
    ) -> Service {
        let service_key = build_service_key(namespace, group_name, service_name);

        // Get protection threshold and metadata from service metadata (brief lock)
        let (protect_threshold, service_meta_map) = self
            .service_metadata
            .get(&service_key)
            .map(|m| (m.protect_threshold, m.metadata.clone()))
            .unwrap_or_default();

        // Snapshot Arc pointers to minimize outer DashMap shard lock hold time.
        // Upstream 3.3.1 never sets ServiceInfo.allIps=true in production code;
        // a true value would bypass the SDK's validate()/empty-push protection.
        let snapshot: Vec<Arc<Instance>> = match self.services.get(&service_key) {
            Some(all_instances) => all_instances
                .iter()
                .map(|e| Arc::clone(e.value()))
                .collect(),
            None => Vec::new(),
        };
        // --- outer shard lock released here ---

        // Single-pass: count total and healthy instances matching cluster filter.
        // Avoids intermediate Vec allocation for cluster_filtered.
        let mut total = 0usize;
        let mut healthy_count = 0usize;
        for inst in &snapshot {
            let cluster_match = cluster.is_empty()
                || cluster == "*"
                || cluster.split(',').any(|c| c.trim() == inst.cluster_name);
            if cluster_match {
                total += 1;
                if inst.healthy {
                    healthy_count += 1;
                }
            }
        }

        let healthy_ratio = if total > 0 {
            healthy_count as f64 / total as f64
        } else {
            1.0
        };

        let protection_triggered = protect_threshold > 0.0 && healthy_ratio < protect_threshold;

        // Second pass: clone only the final set of instances matching all filters.
        // We must iterate again because protection_triggered depends on full counts.
        let instances: Vec<Instance> = snapshot
            .iter()
            .filter(|inst| {
                let cluster_match = cluster.is_empty()
                    || cluster == "*"
                    || cluster.split(',').any(|c| c.trim() == inst.cluster_name);
                let health_match = protection_triggered || !healthy_only || inst.healthy;
                cluster_match && health_match
            })
            .map(|inst| {
                // Storage markers must not reach the caller — see
                // `public_instance`.
                let mut clean = Instance::clone(inst);
                clean.metadata.remove(DISTRO_REMOTE_MARKER);
                clean.metadata.remove(DISTRO_SOURCE_MARKER);
                clean
            })
            .collect();

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64;

        Service {
            name: service_name.to_string(),
            group_name: group_name.to_string(),
            clusters: cluster.to_string(),
            cache_millis: 10000,
            hosts: instances,
            last_ref_time: now,
            checksum: String::new(),
            all_ips: false,
            reach_protection_threshold: protection_triggered,
            metadata: service_meta_map,
            protect_threshold: protect_threshold as f32,
        }
    }

    /// Get service info with protection threshold check
    ///
    /// Returns additional information about protection threshold status
    pub fn get_service_with_protection_info(
        &self,
        namespace: &str,
        group_name: &str,
        service_name: &str,
        cluster: &str,
        healthy_only: bool,
    ) -> (Service, super::ProtectionInfo) {
        let service_key = build_service_key(namespace, group_name, service_name);

        // Get protection threshold and metadata from service metadata (brief lock)
        let (protect_threshold, service_meta_map) = self
            .service_metadata
            .get(&service_key)
            .map(|m| (m.protect_threshold, m.metadata.clone()))
            .unwrap_or_default();

        // Snapshot Arc pointers (brief outer shard lock)
        let snapshot: Vec<Arc<Instance>> = self
            .services
            .get(&service_key)
            .map(|inner| inner.iter().map(|e| Arc::clone(e.value())).collect())
            .unwrap_or_default();
        // --- outer shard lock released ---

        // Single-pass: count total and healthy instances matching cluster filter
        let mut total = 0usize;
        let mut healthy_count = 0usize;
        for inst in &snapshot {
            let cluster_match = cluster.is_empty()
                || cluster == "*"
                || cluster.split(',').any(|c| c.trim() == inst.cluster_name);
            if cluster_match {
                total += 1;
                if inst.healthy {
                    healthy_count += 1;
                }
            }
        }

        let healthy_ratio = if total > 0 {
            healthy_count as f64 / total as f64
        } else {
            1.0
        };

        let protection_triggered = protect_threshold > 0.0 && healthy_ratio < protect_threshold;

        // Second pass: clone only the final set of instances matching all filters
        let instances: Vec<Instance> = snapshot
            .iter()
            .filter(|inst| {
                let cluster_match = cluster.is_empty()
                    || cluster == "*"
                    || cluster.split(',').any(|c| c.trim() == inst.cluster_name);
                let health_match = protection_triggered || !healthy_only || inst.healthy;
                cluster_match && health_match
            })
            .map(|inst| {
                // Storage markers must not reach the caller — see
                // `public_instance`.
                let mut clean = Instance::clone(inst);
                clean.metadata.remove(DISTRO_REMOTE_MARKER);
                clean.metadata.remove(DISTRO_SOURCE_MARKER);
                clean
            })
            .collect();

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64;

        let service = Service {
            name: service_name.to_string(),
            group_name: group_name.to_string(),
            clusters: cluster.to_string(),
            cache_millis: 10000,
            hosts: instances,
            last_ref_time: now,
            checksum: String::new(),
            all_ips: false,
            reach_protection_threshold: protection_triggered,
            metadata: service_meta_map,
            protect_threshold: protect_threshold as f32,
        };

        let protection_info = super::ProtectionInfo {
            threshold: protect_threshold as f32,
            total_instances: total,
            healthy_instances: healthy_count,
            healthy_ratio: healthy_ratio as f32,
            triggered: protection_triggered,
        };

        (service, protection_info)
    }

    /// Get all service keys (for distro protocol sync)
    /// Returns keys in format: namespace@@group@@serviceName
    pub fn get_all_service_keys(&self) -> Vec<String> {
        self.services.iter().map(|e| e.key().clone()).collect()
    }

    /// Count of services without allocating a Vec of keys.
    /// Prefer this over `get_all_service_keys().len()` in logging / metrics paths.
    pub fn service_count(&self) -> usize {
        self.services.len()
    }

    /// List all services in a namespace, in stable lexical order.
    ///
    /// A specific group is a direct `BTreeSet` lookup. The cross-group case
    /// merges the already-sorted per-group sets with a min-heap instead of
    /// cloning every name into one global `BTreeSet`: the merge still yields
    /// bare-name lexical order and cross-group de-duplication, but only the
    /// requested page is materialized. The lexical order and blank-group
    /// "all groups" filter are intentional divergences from upstream's
    /// `HashSet` iteration order; see `docs/compat/review-report.md` §40.
    pub fn list_services(
        &self,
        namespace: &str,
        group_name: &str,
        page_no: i32,
        page_size: i32,
    ) -> (i32, Vec<String>) {
        // Mirrors `ServiceUtil.pageServiceName`: a negative offset is clamped
        // to 0, so `pageNo <= 0` yields the first page instead of wrapping a
        // negative `i32` through `as usize` into an enormous `skip`. Saturating
        // arithmetic keeps `pageSize = i32::MAX` (used by the admin list to
        // fetch everything in one page) from overflowing.
        let offset = (page_no.saturating_sub(1)).max(0) as i64 * page_size.max(0) as i64;
        let page_size = page_size.max(0) as usize;

        if group_name.is_empty() {
            // No group filter: k-way merge the sorted name sets of every group
            // in this namespace. `Reverse` turns `BinaryHeap` into a min-heap;
            // the iterator index breaks ties so the tuple implements `Ord`.
            // Guards are kept alive until the merge finishes, and only the
            // page window allocates owned Strings.
            let ns_prefix = format!("{}@@", namespace);
            let entries: Vec<_> = self
                .service_name_index
                .iter()
                .filter(|entry| entry.key().starts_with(&ns_prefix))
                .collect();

            let mut iters = Vec::with_capacity(entries.len());
            let mut heap = BinaryHeap::with_capacity(entries.len());
            for (idx, entry) in entries.iter().enumerate() {
                let mut iter = entry.value().iter();
                if let Some(name) = iter.next() {
                    heap.push(Reverse((name.as_str(), idx)));
                }
                iters.push(iter);
            }

            let start = offset as usize;
            let end = start.saturating_add(page_size);
            let mut total: usize = 0;
            let mut last: Option<&str> = None;
            let mut paginated = Vec::new();

            while let Some(Reverse((name, idx))) = heap.pop() {
                // Identical bare names in different groups are one entry,
                // matching the old global BTreeSet.
                if last != Some(name) {
                    total += 1;
                    if total > start && total <= end {
                        paginated.push(name.to_string());
                    }
                    last = Some(name);
                }
                if let Some(next) = iters[idx].next() {
                    heap.push(Reverse((next.as_str(), idx)));
                }
            }
            (total as i32, paginated)
        } else {
            // Specific group: direct lookup with ordered iteration.
            let prefix = format!("{}@@{}", namespace, group_name);
            let Some(names) = self.service_name_index.get(&prefix) else {
                return (0, Vec::new());
            };
            let total = names.len() as i32;
            let start = (offset as usize).min(names.len());
            let paginated = names.iter().skip(start).take(page_size).cloned().collect();
            (total, paginated)
        }
    }

    /// Batch register instances (reconciliation model)
    ///
    /// Replaces ALL instances for the given service with the provided list.
    /// This follows the Nacos reconciliation model where batch register
    /// represents the full desired state, not an incremental addition.
    pub fn batch_register_instances(
        &self,
        namespace: &str,
        group_name: &str,
        service_name: &str,
        instances: Vec<Instance>,
    ) -> bool {
        let service_key = build_service_key(namespace, group_name, service_name);

        // Clear existing instances for this service, then register the new ones
        let entry = self.services.entry(service_key.clone()).or_default();
        entry.clear();

        for instance in instances {
            let mut instance = instance;
            instance.weight = batata_api::naming::model::clamp_weight(instance.weight);
            if instance.cluster_name.is_empty() {
                instance.cluster_name = "DEFAULT".to_string();
            }
            instance.service_name = service_name.to_string();
            let instance_key = build_instance_key(&instance);
            entry.insert(instance_key, Arc::new(instance));
        }

        // Update service name index and revision
        self.index_service_name(&service_key);
        self.increment_service_revision(&service_key);
        self.increment_distro_version(&service_key);
        true
    }

    /// Client-scoped batch registration, matching upstream Nacos 3.x
    /// `EphemeralClientOperationServiceImpl#batchRegisterInstance`.
    ///
    /// Upstream publishes a `BatchInstancePublishInfo` into
    /// `client.publishers[service]` (`AbstractClient.addServiceInstance`), so a
    /// batch replaces only what **this connection** previously published for
    /// the service. Other connections' instances and Distro replicas are
    /// untouched. The legacy [`Self::batch_register_instances`] reconciles the
    /// whole service and is retained for non-connection callers/tests only.
    pub fn batch_register_instances_for_connection(
        &self,
        namespace: &str,
        group_name: &str,
        service_name: &str,
        instances: Vec<Instance>,
        connection_id: &str,
    ) -> bool {
        let service_key = build_service_key(namespace, group_name, service_name);
        let old_keys = self.take_connection_service_instance_keys(connection_id, &service_key);

        let empty = {
            let entry = self.services.entry(service_key.clone()).or_default();
            for key in &old_keys {
                entry.remove(key.as_ref());
            }
            for mut instance in instances {
                instance.weight = batata_api::naming::model::clamp_weight(instance.weight);
                if instance.cluster_name.is_empty() {
                    instance.cluster_name = "DEFAULT".to_string();
                }
                instance.service_name = service_name.to_string();
                let instance_key = build_instance_key(&instance);
                entry.insert(instance_key, Arc::new(instance));
            }
            entry.is_empty()
        };

        if !self.service_metadata.contains_key(&service_key) {
            let mut metadata = super::ServiceMetadata::default();
            metadata.ephemeral = self
                .service_ephemeral
                .get(&service_key)
                .map(|flag| *flag)
                .unwrap_or(true);
            self.service_metadata.insert(service_key.clone(), metadata);
        }
        self.index_service_name(&service_key);
        self.increment_service_revision(&service_key);
        self.increment_distro_version(&service_key);
        self.update_empty_state(&service_key, empty);
        true
    }

    /// Replace all ephemeral instances for a service with the provided list.
    ///
    /// This is used by the Distro protocol to reconcile ephemeral instance state
    /// from the responsible node. Persistent (non-ephemeral) instances are preserved.
    pub fn replace_ephemeral_instances(
        &self,
        namespace: &str,
        group_name: &str,
        service_name: &str,
        instances: Vec<Instance>,
    ) -> bool {
        let service_key = build_service_key(namespace, group_name, service_name);

        let entry = self.services.entry(service_key.clone()).or_default();

        // Remove all existing ephemeral instances
        let keys_to_remove: Vec<String> = entry
            .iter()
            .filter(|e| e.value().ephemeral)
            .map(|e| e.key().clone())
            .collect();
        for key in keys_to_remove {
            entry.remove(&key);
        }

        // Insert the new ephemeral instances
        for instance in instances {
            let mut instance = instance;
            instance.weight = batata_api::naming::model::clamp_weight(instance.weight);
            if instance.cluster_name.is_empty() {
                instance.cluster_name = "DEFAULT".to_string();
            }
            instance.service_name = service_name.to_string();
            let instance_key = build_instance_key(&instance);
            entry.insert(instance_key, Arc::new(instance));
        }

        // Increment service revision for change detection
        self.increment_service_revision(&service_key);
        self.increment_distro_version(&service_key);
        true
    }

    /// Record (or clear) the moment a service became empty.
    ///
    /// Keyed on *emptiness* rather than on the generic revision timestamp on purpose:
    /// Distro re-syncs an already-empty service on every cycle and each re-sync bumps
    /// the revision, so a revision-based clock would be refreshed forever and no empty
    /// service could ever expire.
    ///
    /// `empty` MUST be computed from a guard the caller already holds: this method only
    /// touches the separate `service_empty_since` map and deliberately never re-locks
    /// `services`. Re-locking it here would nest a `services` guard inside another one
    /// (`merge_remote_instances` holds a *write* guard), which deadlocks DashMap's
    /// per-shard RwLock — that blocked every naming operation via Distro sync.
    fn update_empty_state(&self, service_key: &str, empty: bool) {
        if empty {
            let now = batata_common::datetime::Utc::now().timestamp_millis();
            self.service_empty_since
                .entry(service_key.to_string())
                .or_insert(now);
        } else {
            self.service_empty_since.remove(service_key);
        }
    }

    /// Remove services that have held no instances for at least `expired_ms`.
    ///
    /// Mirrors Nacos `EmptyServiceAutoCleanerV2#cleanEmptyService`, which reclaims a
    /// service only when no client has instances registered for it **and** it has
    /// stayed empty past `nacos.naming.emptyService.cleanTimeout` (60s default).
    /// Without this reaper every service ever created stays resident, and Distro keeps
    /// re-syncing empty services forever — background work grows without bound and
    /// eventually starves the cluster.
    pub fn clean_empty_services(&self, expired_ms: i64) -> usize {
        let now = batata_common::datetime::Utc::now().timestamp_millis();

        let victims: Vec<String> = self
            .services
            .iter()
            .filter(|e| {
                if !e.value().is_empty() {
                    return false;
                }
                self.service_empty_since
                    .get(e.key())
                    .map(|since| now - *since >= expired_ms)
                    .unwrap_or(false)
            })
            .map(|e| e.key().clone())
            .collect();

        let mut removed = 0usize;
        for key in victims {
            // Re-check immediately before dropping: an instance may have been registered
            // between the scan and now. Removing the whole service entry would
            // otherwise discard a live registration.
            let still_empty = self
                .services
                .get(&key)
                .map(|instances| instances.is_empty())
                .unwrap_or(false);
            if !still_empty {
                self.service_empty_since.remove(&key);
                continue;
            }

            tracing::info!(
                "Empty service auto-clean: dropping service {} (no instances for >= {}ms)",
                key,
                expired_ms
            );
            self.services.remove(&key);
            self.service_empty_since.remove(&key);
            self.service_metadata.remove(&key);
            // The singleton is gone, so the ephemeral flag it carried is gone
            // too — the next registration fixes the flag again (Nacos
            // `EmptyServiceAutoCleanerV2` → `ServiceManager.removeSingleton`).
            self.service_ephemeral.remove(&key);
            self.maybe_unindex_service_name(&key);
            removed += 1;
        }
        removed
    }

    /// Merge remote instances from a Distro sync.
    ///
    /// Adds or updates instances from the sync data. Also removes ephemeral
    /// instances previously synced from the **same source** node that are no
    /// longer in the incoming data — this handles deregistration propagation.
    /// Instances synced from a *different* source are preserved (per-source
    /// reconcile, matching Nacos Distro's client-scoped reconciliation), so a
    /// sync from node X can never delete instances that node Y replicated here.
    ///
    /// `source` is the address of the node that sent this sync. An empty
    /// `source` (the dispossession path) removes *all* remotely-synced
    /// instances for the service key. Locally registered instances (without the
    /// `_distro_remote` marker) are never removed by sync.
    pub fn merge_remote_instances(
        &self,
        namespace: &str,
        group_name: &str,
        service_name: &str,
        instances: Vec<Instance>,
        source: &str,
    ) {
        let service_key = build_service_key(namespace, group_name, service_name);

        // A sync carrying no instances must NOT materialise a service entry: doing so
        // would resurrect services already reclaimed by the empty-service reaper every
        // time a peer broadcasts an empty instance list.
        if instances.is_empty() && !self.services.contains_key(&service_key) {
            return;
        }

        let entry = self.services.entry(service_key.clone()).or_default();

        // Build set of incoming instance keys
        let mut incoming_keys = std::collections::HashSet::new();

        for instance in instances {
            let mut instance = instance;
            instance.weight = batata_api::naming::model::clamp_weight(instance.weight);
            if instance.cluster_name.is_empty() {
                instance.cluster_name = "DEFAULT".to_string();
            }
            instance.service_name = service_name.to_string();
            // Mark as remotely synced and record the origin source node.
            instance
                .metadata
                .insert(DISTRO_REMOTE_MARKER.to_string(), "true".to_string());
            if source.is_empty() {
                instance.metadata.remove(DISTRO_SOURCE_MARKER);
            } else {
                instance
                    .metadata
                    .insert(DISTRO_SOURCE_MARKER.to_string(), source.to_string());
            }
            let instance_key = build_instance_key(&instance);
            incoming_keys.insert(instance_key.clone());
            // Only insert if the key doesn't already exist as a locally-registered
            // instance (without _distro_remote marker). This prevents distro sync
            // from overwriting local gRPC-registered instances with remote-marked
            // copies, which would cause cleanup_non_responsible_keys to delete them.
            //
            // A replica from a *previous* owner (src metadata pointing at another
            // node) IS overwritten, so `_distro_source` follows the current owner.
            // That is what lets ownership transfer when a client reconnects to a
            // different node: the new owner's syncs re-tag the replica, and only
            // then can the new owner's empty sync garbage-collect it.
            let should_insert = entry
                .get(&instance_key)
                .map(|existing| is_distro_replica(existing.value()))
                .unwrap_or(true); // No existing entry → insert
            if should_insert {
                entry.insert(instance_key, Arc::new(instance));
            }
        }

        // Remove ephemeral instances previously synced from remote that are
        // no longer in the incoming data. Scope the removal by `source` so a
        // sync from node X only ever garbage-collects node X's own replicas
        // (and `source.is_empty()` wipes every remote replica, used by the
        // dispossession path).
        let keys_to_remove: Vec<String> = entry
            .iter()
            .filter(|e| {
                let is_remote = e.value().ephemeral && is_distro_replica(e.value());
                if !is_remote {
                    return false;
                }
                let same_source = source.is_empty()
                    || e.value()
                        .metadata
                        .get(DISTRO_SOURCE_MARKER)
                        .map(|v| v == source)
                        .unwrap_or(false);
                same_source && !incoming_keys.contains(e.key())
            })
            .map(|e| e.key().clone())
            .collect();
        for key in keys_to_remove {
            entry.remove(&key);
        }

        // Only `revision` moves here — deliberately NOT `distro_version`: that
        // counter tracks *this node's own* mutations and is what peers compare
        // against, so replaying a peer's data must leave it untouched.
        self.increment_service_revision(&service_key);
        self.update_empty_state(&service_key, entry.is_empty());
    }

    /// Batch deregister instances
    pub fn batch_deregister_instances(
        &self,
        namespace: &str,
        group_name: &str,
        service_name: &str,
        instances: &[Instance],
    ) -> bool {
        for instance in instances {
            self.deregister_instance(namespace, group_name, service_name, instance);
        }
        true
    }

    /// Update instance heartbeat
    pub fn heartbeat(
        &self,
        namespace: &str,
        group_name: &str,
        service_name: &str,
        ip: &str,
        port: i32,
        cluster_name: &str,
    ) -> bool {
        let service_key = build_service_key(namespace, group_name, service_name);
        let instance_key = build_instance_key_parts(ip, port, cluster_name);

        if let Some(instances) = self.services.get(&service_key)
            && let Some(entry) = instances.get(&instance_key)
        {
            if !entry.healthy {
                let mut updated = (**entry).clone();
                updated.healthy = true;
                drop(entry);
                instances.insert(instance_key, Arc::new(updated));
            }
            return true;
        }
        false
    }

    /// Update instance health status (for V2 Health API)
    #[allow(clippy::too_many_arguments)]
    pub fn update_instance_health(
        &self,
        namespace: &str,
        group_name: &str,
        service_name: &str,
        ip: &str,
        port: i32,
        cluster_name: &str,
        healthy: bool,
    ) -> bool {
        let service_key = build_service_key(namespace, group_name, service_name);
        let instance_key = build_instance_key_parts(ip, port, cluster_name);

        if let Some(instances) = self.services.get(&service_key)
            && let Some(entry) = instances.get(&instance_key)
        {
            if entry.healthy != healthy {
                let mut updated = (**entry).clone();
                updated.healthy = healthy;
                drop(entry);
                instances.insert(instance_key, Arc::new(updated));
                // A health flip is a local mutation of this service, so the
                // distro version has to move — otherwise a health-only sync
                // that never reached a peer carries the old version and the
                // verify loop would consider that peer up to date.
                self.increment_distro_version(&service_key);
            }
            return true;
        }
        false
    }

    /// Get instance count for a service
    pub fn get_instance_count(
        &self,
        namespace: &str,
        group_name: &str,
        service_name: &str,
    ) -> usize {
        let service_key = build_service_key(namespace, group_name, service_name);

        self.services
            .get(&service_key)
            .map(|instances| instances.len())
            .unwrap_or(0)
    }

    /// Keys of every in-memory **persistent** instance.
    ///
    /// Returns `(namespace, group, service, instance_key)` tuples, where
    /// `instance_key` is the `ip#port#cluster` storage key. Ephemeral
    /// instances are deliberately excluded: they come from Distro heartbeats
    /// rather than the Raft state machine, so a snapshot install must not
    /// touch them.
    ///
    /// Used by the Raft apply-back hook to reconcile the in-memory view after
    /// a snapshot install replaces `CF_INSTANCES` wholesale.
    pub fn persistent_instance_keys(&self) -> Vec<(String, String, String, String)> {
        let mut keys = Vec::new();
        for entry in self.services.iter() {
            let Some((ns, group, service)) = parse_service_key(entry.key()) else {
                continue;
            };
            for instance in entry.value().iter() {
                if instance.value().ephemeral {
                    continue;
                }
                keys.push((
                    ns.to_string(),
                    group.to_string(),
                    service.to_string(),
                    instance.key().clone(),
                ));
            }
        }
        keys
    }

    /// Get healthy instance count for a service
    pub fn get_healthy_instance_count(
        &self,
        namespace: &str,
        group_name: &str,
        service_name: &str,
    ) -> usize {
        let service_key = build_service_key(namespace, group_name, service_name);

        // Brief lock: count directly during iteration (no nested access)
        self.services
            .get(&service_key)
            .map(|instances| instances.iter().filter(|e| e.value().healthy).count())
            .unwrap_or(0)
    }

    /// Check if a service exists (has metadata or is registered, even with 0 instances)
    pub fn service_exists(&self, namespace: &str, group_name: &str, service_name: &str) -> bool {
        let service_key = build_service_key(namespace, group_name, service_name);
        self.service_metadata.contains_key(&service_key) || self.services.contains_key(&service_key)
    }

    /// Delete an **empty** service.
    ///
    /// Both `DELETE /nacos/v2/ns/service` and `DELETE /v3/admin/ns/service`
    /// route through here so the "must exist and must be empty" gate cannot
    /// drift between the two handlers. Upstream applies exactly the same two
    /// checks in `ServiceOperatorV2Impl.delete`, and unlike upstream it counts
    /// instances across *all* clusters (matching `getPushData().getHosts()`).
    pub fn delete_service(
        &self,
        namespace: &str,
        group_name: &str,
        service_name: &str,
    ) -> Result<(), DeleteServiceError> {
        if !self.service_exists(namespace, group_name, service_name) {
            return Err(DeleteServiceError::NotFound);
        }
        let count = self.get_instance_count(namespace, group_name, service_name);
        if count > 0 {
            return Err(DeleteServiceError::NotEmpty { count });
        }
        self.delete_service_metadata(namespace, group_name, service_name);

        // Upstream's apply side (`ServiceMetadataProcessor.deleteServiceMetadata`)
        // also does `removeSingleton` + `serviceStorage.removeData`, so the
        // service stops existing entirely rather than lingering as an empty
        // shell. Dropping the shell is what makes a repeat delete report
        // `NotFound` instead of silently succeeding.
        let service_key = build_service_key(namespace, group_name, service_name);
        let removed = self
            .services
            .remove_if(&service_key, |_, instances| instances.is_empty());
        if removed.is_some() {
            self.service_empty_since.remove(&service_key);
            self.maybe_unindex_service_name(&service_key);
        }
        Ok(())
    }
}
