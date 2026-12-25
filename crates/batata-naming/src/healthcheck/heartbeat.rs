//! Heartbeat checking module
//!
//! This module provides heartbeat monitoring that matches Nacos implementation:
//! - UnhealthyInstanceChecker: marks instances as unhealthy if heartbeat times out
//! - ExpiredInstanceChecker: deletes instances if expired
//!
//! This implementation maintains an internal map tracking last heartbeat times,
//! which allows full functionality without modifying the Instance model.

use super::config::HealthCheckConfig;
use super::interceptor::HealthCheckInterceptorChain;
use crate::service::{NamingService, build_instance_key_parts};
use batata_common::datetime::DateTimeExt;
use dashmap::DashMap;
use std::sync::Arc;
use std::time::Duration;
use tracing::{debug, info, warn};

/// Key for tracking instance heartbeats
type InstanceKey = String;

/// Heartbeat tracking entry
#[derive(Clone, Debug)]
pub struct HeartbeatEntry {
    namespace: String,
    group_name: String,
    service_name: String,
    ip: String,
    port: i32,
    cluster_name: String,
    last_heartbeat: i64,
    heartbeat_timeout: i64,
    ip_delete_timeout: i64,
    /// Whether this is an ephemeral instance. Persistent instances (false) are
    /// not auto-deleted on heartbeat timeout — they use server-side active checks.
    ephemeral: bool,
    /// Precomputed `ip#port#cluster` storage key for the instance. Building it
    /// once at record time avoids a per-tick `format!` and lets the timeout
    /// path use `NamingService::get_instance_by_key` point lookup instead of
    /// cloning and linearly scanning the whole service snapshot.
    instance_key: String,
    /// Precomputed `ip:port` responsibility id used by the interceptor chain.
    /// Also hoisted out of the per-tick loop to avoid a `format!` per instance.
    responsible_id: String,
}

/// Unhealthy instance checker (matches Nacos UnhealthyInstanceChecker)
///
/// This checker monitors ephemeral instances and marks them as unhealthy
/// if they haven't sent a heartbeat within the configured timeout.
pub struct UnhealthyInstanceChecker {
    naming_service: Arc<NamingService>,
    config: Arc<HealthCheckConfig>,
    /// Shared with [`ExpiredInstanceChecker`], which reuses this map instead of
    /// tracking beats a second time. Public so the pair can be wired (and
    /// exercised) without going through `HealthCheckManager`.
    pub heartbeat_map: Arc<DashMap<InstanceKey, HeartbeatEntry>>,
    running: Arc<std::sync::atomic::AtomicBool>,
    interceptor_chain: std::sync::RwLock<Arc<HealthCheckInterceptorChain>>,
}

impl UnhealthyInstanceChecker {
    /// Create a new unhealthy instance checker
    pub fn new(
        naming_service: Arc<NamingService>,
        config: Arc<HealthCheckConfig>,
        interceptor_chain: Arc<HealthCheckInterceptorChain>,
    ) -> Self {
        Self {
            naming_service,
            config,
            heartbeat_map: Arc::new(DashMap::new()),
            running: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            interceptor_chain: std::sync::RwLock::new(interceptor_chain),
        }
    }

    /// Replace the interceptor chain (e.g., upgrading from standalone to cluster mode).
    /// Must be called **before** `start()`.
    pub fn set_interceptor_chain(&self, chain: Arc<HealthCheckInterceptorChain>) {
        *self
            .interceptor_chain
            .write()
            .unwrap_or_else(|e| e.into_inner()) = chain;
    }

    /// Record a heartbeat for an instance
    #[allow(clippy::too_many_arguments)]
    pub fn record_heartbeat(
        &self,
        namespace: &str,
        group_name: &str,
        service_name: &str,
        ip: &str,
        port: i32,
        cluster_name: &str,
        heartbeat_timeout: i64,
        ip_delete_timeout: i64,
        ephemeral: bool,
    ) {
        let key = Self::make_key(namespace, group_name, service_name, ip, port, cluster_name);
        let now = batata_common::datetime::Utc::now().timestamp_millis();

        let entry = HeartbeatEntry {
            namespace: namespace.to_string(),
            group_name: group_name.to_string(),
            service_name: service_name.to_string(),
            ip: ip.to_string(),
            port,
            cluster_name: cluster_name.to_string(),
            last_heartbeat: now,
            heartbeat_timeout,
            ip_delete_timeout,
            ephemeral,
            instance_key: build_instance_key_parts(ip, port, cluster_name),
            responsible_id: format!("{}:{}", ip, port),
        };

        self.heartbeat_map.insert(key.clone(), entry);
        debug!("Recorded heartbeat for {} (ephemeral={})", key, ephemeral);
    }

    /// Remove heartbeat tracking for an instance
    pub fn remove_heartbeat(
        &self,
        namespace: &str,
        group_name: &str,
        service_name: &str,
        ip: &str,
        port: i32,
        cluster_name: &str,
    ) {
        let key = Self::make_key(namespace, group_name, service_name, ip, port, cluster_name);
        self.heartbeat_map.remove(&key);
        debug!("Removed heartbeat tracking for {}", key);
    }

    /// Make instance key
    fn make_key(
        namespace: &str,
        group_name: &str,
        service_name: &str,
        ip: &str,
        port: i32,
        cluster_name: &str,
    ) -> String {
        format!(
            "{}#{}#{}#{}#{}#{}",
            namespace, group_name, service_name, ip, port, cluster_name
        )
    }

    /// Start the checker
    pub async fn start(&self) {
        if self.running.swap(true, std::sync::atomic::Ordering::SeqCst) {
            info!("Unhealthy instance checker already running");
            return;
        }

        info!("Starting unhealthy instance checker");

        let running = self.running.clone();
        let naming_service = self.naming_service.clone();
        let heartbeat_map = self.heartbeat_map.clone();

        let mut interval =
            tokio::time::interval(Duration::from_secs(self.config.heartbeat_interval_secs));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        while running.load(std::sync::atomic::Ordering::SeqCst) {
            interval.tick().await;

            if !self.config.is_enabled() {
                continue;
            }

            let now = batata_common::datetime::Utc::now().timestamp_millis();

            // Check all tracked instances (only those this node is responsible for)
            let chain = self
                .interceptor_chain
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let unhealthy_instances = collect_timed_out_heartbeats(&heartbeat_map, &chain, now);

            // Mark unhealthy instances
            let mut marked_count = 0usize;

            for (key, elapsed) in &unhealthy_instances {
                // Clone entry data to release heartbeat_map lock before calling NamingService.
                // This prevents holding heartbeat_map read lock during potentially slow
                // NamingService operations (which acquire their own DashMap locks).
                let entry_data = heartbeat_map.get(key).map(|e| e.clone());
                // --- heartbeat_map lock released ---

                if let Some(entry) = entry_data {
                    // Point lookup by the precomputed instance key. The old path
                    // cloned the entire service instance list and linearly
                    // scanned it for a single ip/port match; that was O(all
                    // instances in the service) per timed-out heartbeat. The
                    // `ip#port#cluster` key is the exact storage key, so this is
                    // a single DashMap lookup and preserves the cluster scoping
                    // the snapshot filter provided.
                    let instance = naming_service.get_instance_by_key(
                        &entry.namespace,
                        &entry.group_name,
                        &entry.service_name,
                        &entry.instance_key,
                    );

                    if let Some(instance) = instance {
                        // Nacos parity — `UnhealthyInstanceChecker.doCheck()` only acts on
                        // instances that are *still* healthy:
                        //   if (instance.isHealthy() && isUnhealthy(...)) { changeHealthyStatus(...) }
                        // Without this guard the checker re-marks long-dead instances and
                        // re-publishes their health-change / Distro sync on every interval,
                        // forever. Instances that recover are flipped back to healthy by
                        // `heartbeat()`, so a later timeout is still detected.
                        if instance.healthy {
                            info!(
                                "Marking instance {}:{} as unhealthy due to heartbeat timeout (elapsed: {}ms, timeout: {}ms)",
                                entry.ip, entry.port, elapsed, entry.heartbeat_timeout
                            );

                            // `heartbeat()` (client beat) flips an instance back to
                            // *healthy*; to mark it *unhealthy* after a timeout we must
                            // use the explicit health-status setter instead.
                            if naming_service.update_instance_health(
                                &entry.namespace,
                                &entry.group_name,
                                &entry.service_name,
                                &instance.ip,
                                instance.port,
                                &entry.cluster_name,
                                false,
                            ) {
                                marked_count += 1;
                                debug!(
                                    "Successfully marked {}:{} as unhealthy",
                                    instance.ip, instance.port
                                );
                            } else {
                                warn!(
                                    "Failed to mark {}:{} as unhealthy",
                                    instance.ip, instance.port
                                );
                            }
                        }
                    }
                }
            }

            if marked_count > 0 {
                info!(
                    "Marked {} instances as unhealthy due to heartbeat timeout",
                    marked_count
                );
            }
        }

        info!("Unhealthy instance checker stopped");
    }

    /// Stop the checker
    pub fn stop(&self) {
        self.running
            .store(false, std::sync::atomic::Ordering::SeqCst);
        info!("Stopped unhealthy instance checker");
    }

    /// Get number of tracked instances
    pub fn get_tracked_count(&self) -> usize {
        self.heartbeat_map.len()
    }
}

/// Collect heartbeat-expired ephemeral entries this node is responsible for.
///
/// Upstream `IpPortBasedClient.init()` schedules `ClientBeatCheckTaskV2` only
/// when `ephemeral == true`; persistent instances are governed by active
/// `HealthCheckTaskV2` probes and must never be expired by client heartbeats.
fn collect_timed_out_heartbeats(
    heartbeat_map: &DashMap<InstanceKey, HeartbeatEntry>,
    chain: &HealthCheckInterceptorChain,
    now: i64,
) -> Vec<(InstanceKey, i64)> {
    let mut out = Vec::new();
    for entry in heartbeat_map.iter() {
        if !entry.ephemeral {
            continue;
        }
        // The id is precomputed on the entry, so no per-tick `format!`.
        if !chain.should_execute(&entry.responsible_id) {
            continue;
        }
        let elapsed = now - entry.last_heartbeat;
        if elapsed > entry.heartbeat_timeout {
            out.push((entry.key().clone(), elapsed));
        }
    }
    out
}

/// Expired instance checker (matches Nacos ExpiredInstanceChecker)
///
/// This checker monitors ephemeral instances and deletes them
/// if they haven't sent a heartbeat within the delete timeout.
pub struct ExpiredInstanceChecker {
    naming_service: Arc<NamingService>,
    config: Arc<HealthCheckConfig>,
    heartbeat_map: Arc<DashMap<InstanceKey, HeartbeatEntry>>,
    expire_enabled: bool,
    running: Arc<std::sync::atomic::AtomicBool>,
    interceptor_chain: std::sync::RwLock<Arc<HealthCheckInterceptorChain>>,
}

impl ExpiredInstanceChecker {
    /// Create a new expired instance checker
    pub fn new(
        naming_service: Arc<NamingService>,
        config: Arc<HealthCheckConfig>,
        expire_enabled: bool,
        heartbeat_map: Arc<DashMap<InstanceKey, HeartbeatEntry>>,
        interceptor_chain: Arc<HealthCheckInterceptorChain>,
    ) -> Self {
        Self {
            naming_service,
            config,
            heartbeat_map,
            expire_enabled,
            running: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            interceptor_chain: std::sync::RwLock::new(interceptor_chain),
        }
    }

    /// Replace the interceptor chain (e.g., upgrading from standalone to cluster mode).
    /// Must be called **before** `start()`.
    pub fn set_interceptor_chain(&self, chain: Arc<HealthCheckInterceptorChain>) {
        *self
            .interceptor_chain
            .write()
            .unwrap_or_else(|e| e.into_inner()) = chain;
    }

    /// Start the checker
    pub async fn start(&self) {
        if self.running.swap(true, std::sync::atomic::Ordering::SeqCst) {
            info!("Expired instance checker already running");
            return;
        }

        info!("Starting expired instance checker");

        let running = self.running.clone();
        let naming_service = self.naming_service.clone();
        let heartbeat_map = self.heartbeat_map.clone();

        let mut interval =
            tokio::time::interval(Duration::from_secs(self.config.heartbeat_interval_secs));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        while running.load(std::sync::atomic::Ordering::SeqCst) {
            interval.tick().await;

            if !self.config.is_enabled() || !self.expire_enabled {
                continue;
            }

            let now = batata_common::datetime::Utc::now().timestamp_millis();
            let mut expired_instances = Vec::new();

            // Check all tracked instances (only those this node is responsible for)
            let chain = self
                .interceptor_chain
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            for entry in heartbeat_map.iter() {
                // Persistent instances are NOT subject to heartbeat-based expiry.
                // They use server-side active health checks instead (TCP/HTTP/MySQL).
                if !entry.ephemeral {
                    continue;
                }

                // Responsibility check: skip instances assigned to other nodes.
                // The id is precomputed on the entry, so no per-tick `format!`.
                if !chain.should_execute(&entry.responsible_id) {
                    continue;
                }

                let elapsed = now - entry.last_heartbeat;
                if elapsed > entry.ip_delete_timeout {
                    expired_instances.push((entry.key().clone(), elapsed));
                }
            }

            // Delete expired instances
            for (key, elapsed) in &expired_instances {
                // Clone entry data to release heartbeat_map lock before calling NamingService
                let entry_data = heartbeat_map.get(key).map(|e| e.clone());
                // --- heartbeat_map lock released ---

                if let Some(entry) = entry_data {
                    info!(
                        "Deleting expired instance {}:{} (elapsed: {}ms, timeout: {}ms)",
                        entry.ip, entry.port, elapsed, entry.ip_delete_timeout
                    );

                    let instance = crate::model::Instance {
                        ip: entry.ip.clone(),
                        port: entry.port,
                        cluster_name: entry.cluster_name.clone(),
                        ..Default::default()
                    };

                    // Deregister the instance (no heartbeat_map lock held)
                    if naming_service.deregister_instance(
                        &entry.namespace,
                        &entry.group_name,
                        &entry.service_name,
                        &instance,
                    ) {
                        info!(
                            "Successfully deleted expired instance {}:{}",
                            entry.ip, entry.port
                        );
                        heartbeat_map.remove(key);
                    } else {
                        warn!(
                            "Failed to delete expired instance {}:{}",
                            entry.ip, entry.port
                        );
                    }
                }
            }

            if !expired_instances.is_empty() {
                info!("Deleted {} expired instances", expired_instances.len());
            }
        }

        info!("Expired instance checker stopped");
    }

    /// Stop the checker
    pub fn stop(&self) {
        self.running
            .store(false, std::sync::atomic::Ordering::SeqCst);
        info!("Stopped expired instance checker");
    }

    /// Get number of tracked instances
    pub fn get_tracked_count(&self) -> usize {
        self.heartbeat_map.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::atomic::Ordering;

    /// Create a standalone interceptor chain for tests (always allows execution)
    fn test_chain() -> Arc<HealthCheckInterceptorChain> {
        Arc::new(HealthCheckInterceptorChain::standalone(Arc::new(
            HealthCheckConfig::default(),
        )))
    }

    #[test]
    fn test_checker_creation() {
        let naming_service = Arc::new(NamingService::new());
        let config = Arc::new(HealthCheckConfig::default());
        let heartbeat_map = Arc::new(DashMap::new());

        let unhealthy_checker =
            UnhealthyInstanceChecker::new(naming_service.clone(), config.clone(), test_chain());

        let expired_checker =
            ExpiredInstanceChecker::new(naming_service, config, true, heartbeat_map, test_chain());

        // Test that checkers can be created
        assert!(!unhealthy_checker.running.load(Ordering::SeqCst));
        assert!(!expired_checker.running.load(Ordering::SeqCst));
    }

    #[test]
    fn test_heartbeat_recording() {
        let naming_service = Arc::new(NamingService::new());
        let config = Arc::new(HealthCheckConfig::default());
        let checker = UnhealthyInstanceChecker::new(naming_service, config, test_chain());

        checker.record_heartbeat(
            "public",
            "DEFAULT_GROUP",
            "test-service",
            "127.0.0.1",
            8080,
            "DEFAULT",
            15000,
            30000,
            true, // ephemeral
        );

        assert_eq!(checker.get_tracked_count(), 1);

        checker.remove_heartbeat(
            "public",
            "DEFAULT_GROUP",
            "test-service",
            "127.0.0.1",
            8080,
            "DEFAULT",
        );

        assert_eq!(checker.get_tracked_count(), 0);
    }

    #[test]
    fn test_heartbeat_timeout_ignores_persistent_entries() {
        let naming_service = Arc::new(NamingService::new());
        let config = Arc::new(HealthCheckConfig::default());
        let checker = UnhealthyInstanceChecker::new(naming_service, config, test_chain());
        let now = batata_common::datetime::Utc::now().timestamp_millis();

        checker.record_heartbeat(
            "public",
            "DEFAULT_GROUP",
            "test-service",
            "127.0.0.1",
            8080,
            "DEFAULT",
            15000,
            30000,
            true,
        );
        checker.record_heartbeat(
            "public",
            "DEFAULT_GROUP",
            "test-service",
            "127.0.0.1",
            8081,
            "DEFAULT",
            15000,
            30000,
            false,
        );
        for mut entry in checker.heartbeat_map.iter_mut() {
            entry.last_heartbeat = now - 60_000;
        }

        let expired = collect_timed_out_heartbeats(
            &checker.heartbeat_map,
            &checker.interceptor_chain.read().unwrap(),
            now,
        );
        assert_eq!(expired.len(), 1);
        assert!(expired[0].0.contains("8080"), "{:?}", expired[0].0);
    }

    #[test]
    fn test_instance_key() {
        let key = UnhealthyInstanceChecker::make_key(
            "public",
            "DEFAULT_GROUP",
            "test-service",
            "127.0.0.1",
            8080,
            "DEFAULT",
        );
        assert_eq!(
            key,
            "public#DEFAULT_GROUP#test-service#127.0.0.1#8080#DEFAULT"
        );
    }

    #[test]
    fn test_heartbeat_entry_fields() {
        let naming_service = Arc::new(NamingService::new());
        let config = Arc::new(HealthCheckConfig::default());
        let checker = UnhealthyInstanceChecker::new(naming_service, config, test_chain());

        checker.record_heartbeat(
            "test-namespace",
            "test-group",
            "test-service-name",
            "192.168.1.100",
            9090,
            "test-cluster",
            20000,
            40000,
            true, // ephemeral
        );

        let key = checker.heartbeat_map.iter().next().unwrap();
        let entry = key.value();

        assert_eq!(entry.namespace, "test-namespace");
        assert_eq!(entry.group_name, "test-group");
        assert_eq!(entry.service_name, "test-service-name");
        assert_eq!(entry.ip, "192.168.1.100");
        assert_eq!(entry.port, 9090);
        assert_eq!(entry.cluster_name, "test-cluster");
        assert_eq!(entry.heartbeat_timeout, 20000);
        assert_eq!(entry.ip_delete_timeout, 40000);
        assert!(entry.ephemeral);
        assert!(entry.last_heartbeat > 0);
    }

    #[test]
    fn test_multiple_heartbeats_same_instance() {
        let naming_service = Arc::new(NamingService::new());
        let config = Arc::new(HealthCheckConfig::default());
        let checker = UnhealthyInstanceChecker::new(naming_service, config, test_chain());

        // Record initial heartbeat
        checker.record_heartbeat(
            "public",
            "DEFAULT_GROUP",
            "test-service",
            "127.0.0.1",
            8080,
            "DEFAULT",
            15000,
            30000,
            true, // ephemeral
        );

        let first_time = {
            let entry = checker.heartbeat_map.iter().next().unwrap();
            entry.value().last_heartbeat
        };
        // --- DashMap read lock released ---

        // Wait a bit and record another heartbeat (should update the entry)
        std::thread::sleep(std::time::Duration::from_millis(10));

        checker.record_heartbeat(
            "public",
            "DEFAULT_GROUP",
            "test-service",
            "127.0.0.1",
            8080,
            "DEFAULT",
            15000,
            30000,
            true, // ephemeral
        );

        // Should still have only one entry
        assert_eq!(checker.get_tracked_count(), 1);

        // Last heartbeat should be updated
        let updated_time = {
            let entry = checker.heartbeat_map.iter().next().unwrap();
            entry.value().last_heartbeat
        };
        assert!(updated_time > first_time);
    }

    #[test]
    fn test_multiple_instances_different_keys() {
        let naming_service = Arc::new(NamingService::new());
        let config = Arc::new(HealthCheckConfig::default());
        let checker = UnhealthyInstanceChecker::new(naming_service, config, test_chain());

        // Register multiple instances
        checker.record_heartbeat(
            "public",
            "DEFAULT_GROUP",
            "test-service",
            "127.0.0.1",
            8080,
            "DEFAULT",
            15000,
            30000,
            true, // ephemeral
        );

        checker.record_heartbeat(
            "public",
            "DEFAULT_GROUP",
            "test-service",
            "127.0.0.2",
            8080,
            "DEFAULT",
            15000,
            30000,
            true, // ephemeral
        );

        checker.record_heartbeat(
            "public",
            "DEFAULT_GROUP",
            "test-service",
            "127.0.0.1",
            8081,
            "DEFAULT",
            15000,
            30000,
            true, // ephemeral
        );

        // Should track 3 instances
        assert_eq!(checker.get_tracked_count(), 3);
    }

    #[test]
    fn test_expired_checker_without_expire_enabled() {
        let naming_service = Arc::new(NamingService::new());
        let config = Arc::new(HealthCheckConfig::default());
        let heartbeat_map = Arc::new(DashMap::new());

        // Create checker with expire_enabled = false
        let expired_checker = ExpiredInstanceChecker::new(
            naming_service,
            config,
            false, // expire disabled
            heartbeat_map,
            test_chain(),
        );

        assert!(!expired_checker.expire_enabled);
    }

    #[test]
    fn test_expired_checker_with_expire_enabled() {
        let naming_service = Arc::new(NamingService::new());
        let config = Arc::new(HealthCheckConfig::default());
        let heartbeat_map = Arc::new(DashMap::new());

        // Create checker with expire_enabled = true
        let expired_checker = ExpiredInstanceChecker::new(
            naming_service,
            config,
            true, // expire enabled
            heartbeat_map,
            test_chain(),
        );

        assert!(expired_checker.expire_enabled);
    }

    #[test]
    fn test_stop_checker() {
        let naming_service = Arc::new(NamingService::new());
        let config = Arc::new(HealthCheckConfig::default());
        let unhealthy_checker = UnhealthyInstanceChecker::new(naming_service, config, test_chain());

        // Initially not running
        assert!(!unhealthy_checker.running.load(Ordering::SeqCst));

        // Stop should be idempotent
        unhealthy_checker.stop();
        assert!(!unhealthy_checker.running.load(Ordering::SeqCst));

        unhealthy_checker.stop();
        assert!(!unhealthy_checker.running.load(Ordering::SeqCst));
    }

    // Test that simulates the behavior of Nacos's ClientBeatCheckTaskV2Test
    // These tests verify the heartbeat tracking and timeout logic

    #[test]
    fn test_run_healthy_instance_with_recent_heartbeat() {
        // This test simulates testRunHealthyInstanceWithHeartBeat from Nacos
        // A healthy instance with recent heartbeat should remain tracked

        let naming_service = Arc::new(NamingService::new());
        let config = Arc::new(HealthCheckConfig::default());
        let checker = UnhealthyInstanceChecker::new(naming_service, config, test_chain());

        // Simulate instance with recent heartbeat
        let now = batata_common::datetime::Utc::now().timestamp_millis();
        checker.record_heartbeat(
            "test-namespace",
            "test-group",
            "test-service",
            "192.168.1.1",
            8080,
            "DEFAULT",
            15000, // heartbeat_timeout
            30000, // ip_delete_timeout
            true,  // ephemeral
        );

        // Verify the entry is tracked
        assert_eq!(checker.get_tracked_count(), 1);

        // Verify last heartbeat is recent
        let entry = checker.heartbeat_map.iter().next().unwrap();
        let elapsed = now - entry.value().last_heartbeat;
        // Should be very recent (within a few milliseconds)
        assert!(elapsed.abs() < 1000);

        // With a recent heartbeat, the instance should NOT be considered unhealthy
        // (elapsed < heartbeat_timeout)
        assert!(elapsed < 15000);
    }

    #[test]
    fn test_run_unhealthy_instance_without_expire() {
        // This test simulates testRunUnhealthyInstanceWithoutExpire from Nacos
        // An unhealthy instance without expire enabled should remain tracked

        let naming_service = Arc::new(NamingService::new());
        let config = Arc::new(HealthCheckConfig::default());

        // Create unhealthy checker
        let unhealthy_checker =
            UnhealthyInstanceChecker::new(naming_service.clone(), config.clone(), test_chain());

        // Record a heartbeat that will time out
        unhealthy_checker.record_heartbeat(
            "test-namespace",
            "test-group",
            "test-service",
            "192.168.1.2",
            8080,
            "DEFAULT",
            15000,
            30000,
            true, // ephemeral
        );

        // Create expired checker sharing the same heartbeat_map
        let expired_checker = ExpiredInstanceChecker::new(
            naming_service,
            config,
            false, // expire disabled
            unhealthy_checker.heartbeat_map.clone(),
            test_chain(),
        );

        // Verify instance is tracked in both (shared map)
        assert_eq!(unhealthy_checker.get_tracked_count(), 1);
        assert_eq!(expired_checker.get_tracked_count(), 1);

        // Since expire is disabled, instance should remain in the map
        // (this is a basic structural test; the actual deletion behavior
        // is tested in async integration tests)
    }

    #[test]
    fn test_run_unhealthy_instance_with_expire() {
        // This test simulates testRunUnHealthyInstanceWithExpire from Nacos
        // An unhealthy instance with expire enabled would be deleted (in async context)

        let naming_service = Arc::new(NamingService::new());
        let config = Arc::new(HealthCheckConfig::default());

        // Create unhealthy checker
        let unhealthy_checker =
            UnhealthyInstanceChecker::new(naming_service.clone(), config.clone(), test_chain());

        // Record a heartbeat
        unhealthy_checker.record_heartbeat(
            "test-namespace",
            "test-group",
            "test-service",
            "192.168.1.3",
            8080,
            "DEFAULT",
            15000,
            30000,
            true, // ephemeral
        );

        // Create expired checker sharing the same heartbeat_map
        let expired_checker = ExpiredInstanceChecker::new(
            naming_service,
            config,
            true, // expire enabled
            unhealthy_checker.heartbeat_map.clone(),
            test_chain(),
        );

        // Verify instance is tracked
        assert_eq!(unhealthy_checker.get_tracked_count(), 1);
        assert_eq!(expired_checker.get_tracked_count(), 1);

        // Verify expire is enabled
        assert!(expired_checker.expire_enabled);
    }

    #[test]
    fn test_heartbeat_timeout_comparison() {
        // Test comparing heartbeat timeout vs elapsed time
        // This is the core logic of unhealthy instance detection

        let naming_service = Arc::new(NamingService::new());
        let config = Arc::new(HealthCheckConfig::default());
        let checker = UnhealthyInstanceChecker::new(naming_service, config, test_chain());

        // Set a short timeout for testing
        let short_timeout = 500; // 500ms

        checker.record_heartbeat(
            "test-namespace",
            "test-group",
            "test-service",
            "192.168.1.4",
            8080,
            "DEFAULT",
            short_timeout,
            1000,
            true, // ephemeral
        );

        // Wait for timeout
        std::thread::sleep(std::time::Duration::from_millis(600));

        let entry = checker.heartbeat_map.iter().next().unwrap();
        let now = batata_common::datetime::Utc::now().timestamp_millis();
        let elapsed = now - entry.value().last_heartbeat;

        // Verify elapsed time exceeds timeout
        assert!(
            elapsed > short_timeout,
            "elapsed {} > timeout {}",
            elapsed,
            short_timeout
        );

        // This instance should be marked as unhealthy by the checker
        // (actual marking happens in the async start() method)
    }

    #[test]
    fn test_ip_delete_timeout_greater_than_heartbeat_timeout() {
        // Verify that delete timeout is always greater than heartbeat timeout
        // This ensures instances are marked unhealthy before being deleted

        let naming_service = Arc::new(NamingService::new());
        let config = Arc::new(HealthCheckConfig::default());
        let checker = UnhealthyInstanceChecker::new(naming_service, config, test_chain());

        let heartbeat_timeout = 15000;
        let ip_delete_timeout = 30000;

        checker.record_heartbeat(
            "test-namespace",
            "test-group",
            "test-service",
            "192.168.1.5",
            8080,
            "DEFAULT",
            heartbeat_timeout,
            ip_delete_timeout,
            true, // ephemeral
        );

        let entry = checker.heartbeat_map.iter().next().unwrap();

        // Verify delete timeout > heartbeat timeout
        assert!(entry.value().ip_delete_timeout > entry.value().heartbeat_timeout);
        assert_eq!(entry.value().ip_delete_timeout, ip_delete_timeout);
        assert_eq!(entry.value().heartbeat_timeout, heartbeat_timeout);
    }

    #[test]
    fn test_different_namespaces_are_separate() {
        // Verify that instances in different namespaces are tracked separately

        let naming_service = Arc::new(NamingService::new());
        let config = Arc::new(HealthCheckConfig::default());
        let checker = UnhealthyInstanceChecker::new(naming_service, config, test_chain());

        // Register same instance in different namespaces
        checker.record_heartbeat(
            "namespace-1",
            "DEFAULT_GROUP",
            "test-service",
            "127.0.0.1",
            8080,
            "DEFAULT",
            15000,
            30000,
            true, // ephemeral
        );

        checker.record_heartbeat(
            "namespace-2",
            "DEFAULT_GROUP",
            "test-service",
            "127.0.0.1",
            8080,
            "DEFAULT",
            15000,
            30000,
            true, // ephemeral
        );

        // Should have 2 separate entries
        assert_eq!(checker.get_tracked_count(), 2);
    }

    #[test]
    fn test_different_groups_are_separate() {
        // Verify that instances in different groups are tracked separately

        let naming_service = Arc::new(NamingService::new());
        let config = Arc::new(HealthCheckConfig::default());
        let checker = UnhealthyInstanceChecker::new(naming_service, config, test_chain());

        // Register same instance in different groups
        checker.record_heartbeat(
            "public",
            "GROUP_A",
            "test-service",
            "127.0.0.1",
            8080,
            "DEFAULT",
            15000,
            30000,
            true, // ephemeral
        );

        checker.record_heartbeat(
            "public",
            "GROUP_B",
            "test-service",
            "127.0.0.1",
            8080,
            "DEFAULT",
            15000,
            30000,
            true, // ephemeral
        );

        // Should have 2 separate entries
        assert_eq!(checker.get_tracked_count(), 2);
    }

    #[test]
    fn test_different_clusters_are_separate() {
        // Verify that instances in different clusters are tracked separately

        let naming_service = Arc::new(NamingService::new());
        let config = Arc::new(HealthCheckConfig::default());
        let checker = UnhealthyInstanceChecker::new(naming_service, config, test_chain());

        // Register same instance in different clusters
        checker.record_heartbeat(
            "public",
            "DEFAULT_GROUP",
            "test-service",
            "127.0.0.1",
            8080,
            "cluster-A",
            15000,
            30000,
            true, // ephemeral
        );

        checker.record_heartbeat(
            "public",
            "DEFAULT_GROUP",
            "test-service",
            "127.0.0.1",
            8080,
            "cluster-B",
            15000,
            30000,
            true, // ephemeral
        );

        // Should have 2 separate entries
        assert_eq!(checker.get_tracked_count(), 2);
    }

    #[test]
    fn test_precomputed_keys_enable_point_lookup() {
        let naming_service = Arc::new(NamingService::new());
        let config = Arc::new(HealthCheckConfig::default());
        let checker = UnhealthyInstanceChecker::new(naming_service.clone(), config, test_chain());

        checker.record_heartbeat(
            "public",
            "DEFAULT_GROUP",
            "svc",
            "10.0.0.1",
            8080,
            "DEFAULT",
            15000,
            30000,
            true,
        );

        // The per-tick hot path must not rebuild these with `format!`; it reads
        // them from the entry. Assert they are precomputed and exact — removing
        // either field breaks this test (and the point-lookup path).
        let guard = checker.heartbeat_map.iter().next().unwrap();
        let entry = guard.value().clone();
        drop(guard);
        assert_eq!(entry.responsible_id, "10.0.0.1:8080");
        assert_eq!(entry.instance_key, "10.0.0.1#8080#DEFAULT");

        // The timeout path uses a single point lookup with the precomputed
        // instance key instead of cloning and scanning the whole service.
        // Registering the same instance must make that lookup succeed.
        let instance = crate::model::Instance {
            ip: "10.0.0.1".to_string(),
            port: 8080,
            cluster_name: "DEFAULT".to_string(),
            ..Default::default()
        };
        let _ = naming_service.register_instance("public", "DEFAULT_GROUP", "svc", instance);
        let found = naming_service.get_instance_by_key(
            "public",
            "DEFAULT_GROUP",
            "svc",
            &entry.instance_key,
        );
        assert!(
            found.is_some(),
            "point lookup must find the instance by the precomputed key"
        );
        assert_eq!(found.unwrap().ip, "10.0.0.1");
    }
}
