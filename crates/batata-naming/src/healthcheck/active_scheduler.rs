//! Production reconciler for Nacos-compatible active health checks.
//!
//! Upstream Nacos starts a `HealthCheckTaskV2` when an `IpPortBasedClient` is
//! created for a **persistent** instance (`ephemeral=false`), and cancels it
//! when that client is released. Batata's in-memory `NamingService` has no
//! client lifecycle object, so this scheduler periodically reconciles the
//! desired task set against the current persistent instances:
//!
//! * `ephemeral=false`, `enabled=true`, cluster `health_check_type != NONE`
//!   → one `HealthCheckTask` per instance;
//! * everything else → no active probe (ephemeral instances are governed by
//!   heartbeat TTL, matching upstream `ClientBeatCheckTaskV2`).
//!
//! The tasks themselves honor cluster responsibility via the reactor's
//! `HealthCheckInterceptorChain` (keyed by `ip:port`, upstream
//! `DistroMapper.responsible(client.getResponsibleId())`), and publish health
//! transitions through `RaftRequest::PersistentInstanceUpdate` (upstream
//! `PersistentHealthStatusSynchronizer`).

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use batata_common::parse_service_key;
use batata_consistency::raft::RaftNode;
use tracing::{debug, info, warn};

use super::config::HealthCheckConfig;
use super::reactor::HealthCheckReactor;
use super::task::HealthCheckTask;
use crate::service::{ClusterConfig, NamingService};

/// Default reconciliation interval. A new persistent instance starts its
/// first probe within 2s, matching upstream's initial check delay band.
const DEFAULT_RECONCILE_INTERVAL: Duration = Duration::from_secs(2);

/// Reconciles active check tasks against persistent instances in `NamingService`.
pub struct ActiveCheckScheduler {
    naming_service: Arc<NamingService>,
    reactor: Arc<HealthCheckReactor>,
    raft_node: Option<Arc<RaftNode>>,
    config: Arc<HealthCheckConfig>,
    interval: Duration,
    stopped: AtomicBool,
    /// Task ids this scheduler has already submitted to the reactor.
    /// Tracking submitted ids (rather than reading the reactor's async state
    /// back) keeps back-to-back reconciles idempotent even before the reactor
    /// event loop has processed the previous batch.
    tracked: Mutex<HashSet<String>>,
    /// Woken by the Raft apply hook on persistent instance registration so
    /// active checks start immediately instead of waiting for the next
    /// periodic reconcile pass (upstream starts `HealthCheckTaskV2` on client
    /// creation). `notify_one` stores at most one permit, coalescing bursts.
    notify: Arc<tokio::sync::Notify>,
}

/// Debounce window after a registration wake-up before scanning all services,
/// so a 15K registration ramp does not trigger one full reconcile per instance.
const NOTIFY_COALESCE_DELAY: Duration = Duration::from_millis(100);

impl ActiveCheckScheduler {
    /// Create a scheduler backed by the given naming service, reactor and Raft node.
    pub fn new(
        naming_service: Arc<NamingService>,
        reactor: Arc<HealthCheckReactor>,
        raft_node: Option<Arc<RaftNode>>,
        config: Arc<HealthCheckConfig>,
    ) -> Self {
        Self {
            naming_service,
            reactor,
            raft_node,
            config,
            interval: DEFAULT_RECONCILE_INTERVAL,
            stopped: AtomicBool::new(false),
            tracked: Mutex::new(HashSet::new()),
            notify: Arc::new(tokio::sync::Notify::new()),
        }
    }

    /// Override the reconciliation interval (used by tests).
    pub fn with_interval(mut self, interval: Duration) -> Self {
        self.interval = interval;
        self
    }

    /// Shared wake-up handle for the Raft apply hook to signal new persistent
    /// registrations. The scheduler remains idempotent on repeated wakes.
    pub fn notifier(&self) -> Arc<tokio::sync::Notify> {
        self.notify.clone()
    }

    /// Request the background loop to exit.
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Relaxed);
    }

    /// Reconcile active check tasks once; returns the desired task count.
    pub async fn reconcile_once(&self) -> usize {
        let already_tracked = self
            .tracked
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if !self.config.is_enabled() {
            for id in &already_tracked {
                self.reactor.cancel_check_async(id).await;
            }
            self.tracked
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear();
            return 0;
        }

        let mut desired: HashSet<String> = HashSet::new();
        let mut to_schedule: Vec<(String, HealthCheckTask)> = Vec::new();

        for service_key in self.naming_service.get_all_service_keys() {
            let Some((namespace, group, service)) = parse_service_key(&service_key) else {
                warn!("Skipping unparseable service key: {}", service_key);
                continue;
            };
            let snapshot = self
                .naming_service
                .get_instances_snapshot_raw(namespace, group, service, "", false);

            for arc in snapshot {
                // Upstream: active probes only for persistent, enabled instances.
                if arc.ephemeral || !arc.enabled {
                    continue;
                }

                let cluster_config = self
                    .naming_service
                    .get_cluster_config(namespace, group, service, &arc.cluster_name)
                    .unwrap_or_else(|| ClusterConfig {
                        name: arc.cluster_name.clone(),
                        ..Default::default()
                    });
                if cluster_config.health_check_type.to_uppercase() == "NONE" {
                    continue;
                }

                let task_id = format!(
                    "{namespace}:{group}:{service}:{}:{}:{}",
                    arc.ip, arc.port, arc.cluster_name
                );
                desired.insert(task_id.clone());

                if !already_tracked.contains(&task_id) {
                    debug!(
                        "Scheduling active health check for persistent instance {} ({})",
                        task_id, service_key
                    );
                    let task = HealthCheckTask::new(
                        (*arc).clone(),
                        namespace.to_string(),
                        group.to_string(),
                        service.to_string(),
                        cluster_config,
                        self.config.clone(),
                        self.naming_service.clone(),
                        self.raft_node.clone(),
                    );
                    to_schedule.push((task_id, task));
                }
            }
        }

        for (task_id, task) in to_schedule {
            self.reactor.schedule_check_async(task).await;
            self.tracked
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(task_id);
        }

        // Cancel tasks whose instance was deregistered, disabled, turned
        // ephemeral, or whose cluster no longer has active checking.
        let stale: Vec<String> = already_tracked.difference(&desired).cloned().collect();
        for id in stale {
            debug!("Cancelling stale active health check task {}", id);
            self.reactor.cancel_check_async(&id).await;
            self.tracked
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&id);
        }

        desired.len()
    }

    /// Background loop started by the server's `start_health_checkers`.
    pub async fn start(&self) {
        info!(
            interval_secs = self.interval.as_secs(),
            "Nacos active health check scheduler started"
        );
        let mut ticker = tokio::time::interval(self.interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        while !self.stopped.load(Ordering::Relaxed) {
            tokio::select! {
                _ = ticker.tick() => {}
                _ = self.notify.notified() => {
                    // Coalesce a burst of registrations into one reconcile.
                    tokio::time::sleep(NOTIFY_COALESCE_DELAY).await;
                }
            }
            self.reconcile_once().await;
        }
        info!("Nacos active health check scheduler stopped");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Instance;

    fn persistent(ip: &str, port: i32) -> Instance {
        Instance {
            ip: ip.to_string(),
            port,
            cluster_name: "DEFAULT".to_string(),
            service_name: "svc".to_string(),
            healthy: true,
            enabled: true,
            ephemeral: false,
            ..Default::default()
        }
    }

    fn ephemeral(ip: &str, port: i32) -> Instance {
        Instance {
            ephemeral: true,
            ..persistent(ip, port)
        }
    }

    async fn wait_for_reactor_tasks(reactor: &HealthCheckReactor, expected: usize) {
        for _ in 0..50 {
            if reactor.get_active_task_count() == expected {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(reactor.get_active_task_count(), expected);
    }

    #[tokio::test]
    async fn scheduler_selects_only_persistent_enabled_instances() {
        let naming = Arc::new(NamingService::new());
        let config = Arc::new(HealthCheckConfig::default());
        let reactor = Arc::new(HealthCheckReactor::new(naming.clone(), config.clone()));
        let scheduler = ActiveCheckScheduler::new(naming.clone(), reactor.clone(), None, config);

        naming.register_instance(
            "public",
            "DEFAULT_GROUP",
            "svc",
            persistent("10.0.0.1", 8080),
        );
        naming.register_instance(
            "public",
            "DEFAULT_GROUP",
            "svc",
            ephemeral("10.0.0.2", 8080),
        );
        let mut disabled = persistent("10.0.0.3", 8080);
        disabled.enabled = false;
        naming.register_instance("public", "DEFAULT_GROUP", "svc", disabled);

        assert_eq!(scheduler.reconcile_once().await, 1);
        wait_for_reactor_tasks(&reactor, 1).await;
        assert_eq!(
            reactor.get_all_task_ids(),
            vec!["public:DEFAULT_GROUP:svc:10.0.0.1:8080:DEFAULT"]
        );

        // Idempotent on the second pass.
        assert_eq!(scheduler.reconcile_once().await, 1);
        assert_eq!(reactor.get_active_task_count(), 1);
    }

    /// Upstream `HealthCheckTaskV2` checks every service published by the same
    /// `ip:port` client with that service's own ClusterMetadata. Two services
    /// sharing one instance address must therefore get distinct check tasks.
    #[tokio::test]
    async fn distinct_services_sharing_ip_port_get_distinct_tasks() {
        let naming = Arc::new(NamingService::new());
        let config = Arc::new(HealthCheckConfig::default());
        let reactor = Arc::new(HealthCheckReactor::new(naming.clone(), config.clone()));
        let scheduler = ActiveCheckScheduler::new(naming.clone(), reactor.clone(), None, config);

        naming.register_instance(
            "public",
            "DEFAULT_GROUP",
            "svc-a",
            persistent("10.0.0.1", 8080),
        );
        naming.register_instance(
            "public",
            "DEFAULT_GROUP",
            "svc-b",
            persistent("10.0.0.1", 8080),
        );

        assert_eq!(scheduler.reconcile_once().await, 2);
        wait_for_reactor_tasks(&reactor, 2).await;
        let mut ids = reactor.get_all_task_ids();
        ids.sort();
        assert_eq!(
            ids,
            vec![
                "public:DEFAULT_GROUP:svc-a:10.0.0.1:8080:DEFAULT",
                "public:DEFAULT_GROUP:svc-b:10.0.0.1:8080:DEFAULT",
            ]
        );
    }

    #[tokio::test]
    async fn scheduler_cancels_tasks_when_instances_disappear_or_cluster_disables_checks() {
        let naming = Arc::new(NamingService::new());
        let config = Arc::new(HealthCheckConfig::default());
        let reactor = Arc::new(HealthCheckReactor::new(naming.clone(), config.clone()));
        let scheduler = ActiveCheckScheduler::new(naming.clone(), reactor.clone(), None, config);

        naming.register_instance(
            "public",
            "DEFAULT_GROUP",
            "svc",
            persistent("10.0.0.1", 8080),
        );
        assert_eq!(scheduler.reconcile_once().await, 1);
        wait_for_reactor_tasks(&reactor, 1).await;

        naming.deregister_instance(
            "public",
            "DEFAULT_GROUP",
            "svc",
            &persistent("10.0.0.1", 8080),
        );
        assert_eq!(scheduler.reconcile_once().await, 0);
        wait_for_reactor_tasks(&reactor, 0).await;

        naming.register_instance(
            "public",
            "DEFAULT_GROUP",
            "svc",
            persistent("10.0.0.1", 8080),
        );
        naming
            .create_cluster_config(
                "public",
                "DEFAULT_GROUP",
                "svc",
                "DEFAULT",
                "NONE",
                80,
                true,
                Default::default(),
            )
            .unwrap();
        assert_eq!(scheduler.reconcile_once().await, 0);
        wait_for_reactor_tasks(&reactor, 0).await;
    }
}
