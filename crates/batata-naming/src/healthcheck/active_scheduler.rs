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
use tokio::sync::{Notify, mpsc};
use tracing::{debug, info, warn};

use super::config::HealthCheckConfig;
use super::reactor::HealthCheckReactor;
use super::task::HealthCheckTask;
use crate::model::Instance;
use crate::service::{ClusterConfig, NamingService};

/// Default reconciliation interval. The periodic pass is a safety net for
/// state drift; registration/deregistration itself is applied incrementally
/// via [`ActiveCheckEvent`], matching upstream's client-lifecycle task create
/// and cancel semantics.
const DEFAULT_RECONCILE_INTERVAL: Duration = Duration::from_secs(2);

/// Bounded capacity of the delta-event channel. A 15K persistent ramp can
/// enqueue fast without blocking the synchronous Raft apply thread; overflow
/// coalesces into a single full reconcile.
const DEFAULT_EVENT_CHANNEL_CAPACITY: usize = 4096;

/// Incremental active-check event emitted by the Raft apply hook.
///
/// Upstream Nacos creates a `HealthCheckTaskV2` when a persistent
/// `IpPortBasedClient` is created and cancels it when the client is released.
/// Carrying the concrete instance identity lets batata do the same in O(1)
/// instead of rescanning all services on every wake-up.
#[derive(Debug)]
pub enum ActiveCheckEvent {
    /// A persistent instance was registered (or re-enabled / moved).
    Register {
        /// Namespace id.
        namespace: String,
        /// Group name.
        group: String,
        /// Service name.
        service: String,
        /// Instance to probe (persistent, enabled check not yet verified).
        instance: Box<Instance>,
    },
    /// A persistent instance was deregistered (or disabled / moved away).
    Deregister {
        /// Full reactor task id (`ns:group:svc:ip:port:cluster`).
        task_id: String,
    },
}

/// Shared, non-blocking wake-up handle between the Raft apply hook and
/// [`ActiveCheckScheduler`]. Safe to call from the synchronous Raft apply
/// thread; never awaits or holds a lock across an await point.
#[derive(Clone)]
pub struct ActiveCheckNotifier {
    sender: mpsc::Sender<ActiveCheckEvent>,
    fallback: Arc<Notify>,
}

impl ActiveCheckNotifier {
    fn new(capacity: usize) -> (Self, mpsc::Receiver<ActiveCheckEvent>) {
        let (sender, receiver) = mpsc::channel(capacity);
        (
            Self {
                sender,
                fallback: Arc::new(Notify::new()),
            },
            receiver,
        )
    }

    /// Enqueue a delta event. On a full or closed channel, coalesce into one
    /// full reconcile so no registration is ever lost.
    pub fn notify_event(&self, event: ActiveCheckEvent) {
        if let Err(err) = self.sender.try_send(event) {
            debug!(
                "Active check event channel unavailable ({}), requesting full reconcile",
                err
            );
            self.fallback.notify_one();
        }
    }

    /// Request a full reconciliation (snapshot install or wholesale change).
    pub fn notify_full(&self) {
        self.fallback.notify_one();
    }

    /// Construct a notifier with an explicit channel capacity for tests.
    #[cfg(test)]
    pub(crate) fn new_for_test(capacity: usize) -> (Self, mpsc::Receiver<ActiveCheckEvent>) {
        Self::new(capacity)
    }

    /// Whether a full-reconcile permit is pending (test helper).
    #[cfg(test)]
    pub(crate) async fn full_reconcile_signaled(&self) -> bool {
        tokio::time::timeout(Duration::from_millis(20), self.fallback.notified())
            .await
            .is_ok()
    }
}

/// Stable reactor task id shared by the delta and periodic paths.
pub(crate) fn active_check_task_id(
    namespace: &str,
    group: &str,
    service: &str,
    ip: &str,
    port: i32,
    cluster_name: &str,
) -> String {
    format!("{namespace}:{group}:{service}:{ip}:{port}:{cluster_name}")
}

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
    notifier: ActiveCheckNotifier,
    fallback: Arc<Notify>,
    /// Taken once by `start()` so the background loop owns the receiver.
    receiver: Mutex<Option<mpsc::Receiver<ActiveCheckEvent>>>,
}

impl ActiveCheckScheduler {
    /// Create a scheduler backed by the given naming service, reactor and Raft node.
    pub fn new(
        naming_service: Arc<NamingService>,
        reactor: Arc<HealthCheckReactor>,
        raft_node: Option<Arc<RaftNode>>,
        config: Arc<HealthCheckConfig>,
    ) -> Self {
        Self::with_event_channel_capacity(
            naming_service,
            reactor,
            raft_node,
            config,
            DEFAULT_EVENT_CHANNEL_CAPACITY,
        )
    }

    /// Create a scheduler with an explicit delta-event channel capacity (used
    /// by tests to exercise overflow fallback deterministically).
    pub(crate) fn with_event_channel_capacity(
        naming_service: Arc<NamingService>,
        reactor: Arc<HealthCheckReactor>,
        raft_node: Option<Arc<RaftNode>>,
        config: Arc<HealthCheckConfig>,
        capacity: usize,
    ) -> Self {
        let (notifier, receiver) = ActiveCheckNotifier::new(capacity);
        let fallback = notifier.fallback.clone();
        Self {
            naming_service,
            reactor,
            raft_node,
            config,
            interval: DEFAULT_RECONCILE_INTERVAL,
            stopped: AtomicBool::new(false),
            tracked: Mutex::new(HashSet::new()),
            notifier,
            fallback,
            receiver: Mutex::new(Some(receiver)),
        }
    }

    /// Override the reconciliation interval (used by tests).
    pub fn with_interval(mut self, interval: Duration) -> Self {
        self.interval = interval;
        self
    }

    /// Shared wake-up handle for the Raft apply hook.
    pub fn notifier(&self) -> ActiveCheckNotifier {
        self.notifier.clone()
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

                let task_id = active_check_task_id(
                    namespace,
                    group,
                    service,
                    &arc.ip,
                    arc.port,
                    &arc.cluster_name,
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

    /// Apply one incremental event without scanning unrelated services.
    /// Mirrors upstream `HealthCheckTaskV2` creation/cancellation per client.
    pub async fn apply_event(&self, event: ActiveCheckEvent) -> usize {
        match event {
            ActiveCheckEvent::Register {
                namespace,
                group,
                service,
                instance,
            } => {
                let task_id = active_check_task_id(
                    &namespace,
                    &group,
                    &service,
                    &instance.ip,
                    instance.port,
                    &instance.cluster_name,
                );
                let cluster_name = if instance.cluster_name.is_empty() {
                    "DEFAULT".to_string()
                } else {
                    instance.cluster_name.clone()
                };
                let cluster_config = self
                    .naming_service
                    .get_cluster_config(&namespace, &group, &service, &cluster_name)
                    .unwrap_or_else(|| ClusterConfig {
                        name: cluster_name,
                        ..Default::default()
                    });
                let should_probe = self.config.is_enabled()
                    && !instance.ephemeral
                    && instance.enabled
                    && cluster_config.health_check_type.to_uppercase() != "NONE";
                if !should_probe {
                    self.cancel_tracked(&task_id).await;
                    return 0;
                }
                if self
                    .tracked
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .contains(&task_id)
                {
                    return 1;
                }
                debug!(
                    "Scheduling active health check for persistent instance {} (delta wake-up)",
                    task_id
                );
                let task = HealthCheckTask::new(
                    *instance,
                    namespace,
                    group,
                    service,
                    cluster_config,
                    self.config.clone(),
                    self.naming_service.clone(),
                    self.raft_node.clone(),
                );
                self.reactor.schedule_check_async(task).await;
                self.tracked
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(task_id);
                1
            }
            ActiveCheckEvent::Deregister { task_id } => {
                self.cancel_tracked(&task_id).await;
                0
            }
        }
    }

    /// Cancel a task only if this scheduler owns it, keeping back-to-back
    /// events and the periodic reconcile identical in behavior.
    async fn cancel_tracked(&self, task_id: &str) {
        let removed = self
            .tracked
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(task_id);
        if removed {
            debug!("Cancelling stale active health check task {}", task_id);
            self.reactor.cancel_check_async(task_id).await;
        }
    }

    /// Background loop started by the server's `start_health_checkers`.
    pub async fn start(&self) {
        info!(
            interval_secs = self.interval.as_secs(),
            "Nacos active health check scheduler started"
        );
        let mut receiver = match self
            .receiver
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            Some(rx) => rx,
            None => {
                warn!("Active health check scheduler started more than once; ignoring");
                return;
            }
        };
        let mut ticker = tokio::time::interval(self.interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        while !self.stopped.load(Ordering::Relaxed) {
            tokio::select! {
                _ = ticker.tick() => {
                    self.reconcile_once().await;
                }
                event = receiver.recv() => {
                    match event {
                        Some(event) => {
                            self.apply_event(event).await;
                        }
                        None => break,
                    }
                }
                _ = self.fallback.notified() => {
                    // Overflow or wholesale state change: full reconcile.
                    self.reconcile_once().await;
                }
            }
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

    /// A Register event must create only that instance's check task in O(1),
    /// without waiting for the 2s periodic reconcile or scanning unrelated
    /// instances that happen to exist in NamingService.
    #[tokio::test]
    async fn register_event_schedules_single_task_without_full_reconcile() {
        let naming = Arc::new(NamingService::new());
        let config = Arc::new(HealthCheckConfig::default());
        let reactor = Arc::new(HealthCheckReactor::new(naming.clone(), config.clone()));
        let scheduler = Arc::new(ActiveCheckScheduler::new(
            naming.clone(),
            reactor.clone(),
            None,
            config,
        ));
        let notifier = scheduler.notifier();

        let runner = {
            let scheduler = scheduler.clone();
            tokio::spawn(async move { scheduler.start().await })
        };
        // Wait out the immediate startup reconcile tick.
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(reactor.get_active_task_count(), 0);

        // Unrelated instance exists in NamingService but has no event.
        naming.register_instance(
            "public",
            "DEFAULT_GROUP",
            "svc",
            persistent("10.0.0.1", 8080),
        );
        notifier.notify_event(ActiveCheckEvent::Register {
            namespace: "public".to_string(),
            group: "DEFAULT_GROUP".to_string(),
            service: "svc".to_string(),
            instance: Box::new(persistent("10.0.0.2", 8080)),
        });

        tokio::time::timeout(Duration::from_millis(300), async {
            wait_for_reactor_tasks(&reactor, 1).await;
        })
        .await
        .expect("delta Register must schedule before the 2s periodic tick");
        assert_eq!(
            reactor.get_all_task_ids(),
            vec!["public:DEFAULT_GROUP:svc:10.0.0.2:8080:DEFAULT"]
        );

        scheduler.stop();
        runner.abort();
    }

    /// A Deregister event must cancel its task immediately instead of waiting
    /// for the periodic reconcile pass.
    #[tokio::test]
    async fn deregister_event_cancels_task_without_full_reconcile() {
        let naming = Arc::new(NamingService::new());
        let config = Arc::new(HealthCheckConfig::default());
        let reactor = Arc::new(HealthCheckReactor::new(naming.clone(), config.clone()));
        let scheduler = Arc::new(ActiveCheckScheduler::new(
            naming.clone(),
            reactor.clone(),
            None,
            config,
        ));
        let notifier = scheduler.notifier();

        naming.register_instance(
            "public",
            "DEFAULT_GROUP",
            "svc",
            persistent("10.0.0.1", 8080),
        );
        assert_eq!(scheduler.reconcile_once().await, 1);
        wait_for_reactor_tasks(&reactor, 1).await;

        let runner = {
            let scheduler = scheduler.clone();
            tokio::spawn(async move { scheduler.start().await })
        };
        // Let the immediate startup reconcile finish before emitting the delta.
        tokio::time::sleep(Duration::from_millis(30)).await;
        let instance = persistent("10.0.0.1", 8080);
        naming.deregister_instance("public", "DEFAULT_GROUP", "svc", &instance);
        notifier.notify_event(ActiveCheckEvent::Deregister {
            task_id: "public:DEFAULT_GROUP:svc:10.0.0.1:8080:DEFAULT".to_string(),
        });
        tokio::time::timeout(Duration::from_millis(300), async {
            wait_for_reactor_tasks(&reactor, 0).await;
        })
        .await
        .expect("delta Deregister must cancel before the 2s periodic tick");

        scheduler.stop();
        runner.abort();
    }

    /// Overflow of the bounded delta channel must fall back to one full
    /// reconcile rather than losing registrations.
    #[tokio::test]
    async fn delta_channel_overflow_falls_back_to_full_reconcile() {
        let naming = Arc::new(NamingService::new());
        let config = Arc::new(HealthCheckConfig::default());
        let reactor = Arc::new(HealthCheckReactor::new(naming.clone(), config.clone()));
        let scheduler = Arc::new(ActiveCheckScheduler::with_event_channel_capacity(
            naming.clone(),
            reactor.clone(),
            None,
            config,
            1,
        ));
        let notifier = scheduler.notifier();

        let runner = {
            let scheduler = scheduler.clone();
            tokio::spawn(async move { scheduler.start().await })
        };
        // Wait out the immediate startup reconcile tick on empty state.
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(reactor.get_active_task_count(), 0);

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
            persistent("10.0.0.2", 8080),
        );
        // First event fits, second overflows and sets the full-reconcile permit.
        for ip in ["10.0.0.1", "10.0.0.2"] {
            notifier.notify_event(ActiveCheckEvent::Register {
                namespace: "public".to_string(),
                group: "DEFAULT_GROUP".to_string(),
                service: "svc".to_string(),
                instance: Box::new(persistent(ip, 8080)),
            });
        }
        tokio::time::timeout(Duration::from_millis(300), async {
            wait_for_reactor_tasks(&reactor, 2).await;
        })
        .await
        .expect("overflow fallback must reconcile both instances");

        scheduler.stop();
        runner.abort();
    }
}
