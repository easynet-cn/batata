//! Batata health check module (Nacos-compatible)
//!
//! This module provides health checking functionality compatible with the Nacos implementation
//! including TCP, HTTP health checks, heartbeat monitoring, and
//! automatic instance expiration.

pub mod active_scheduler;
pub mod checker;
pub mod config;
pub mod configurer;
pub mod deregister_monitor;
pub mod factory;
pub mod heartbeat;
pub mod interceptor;
pub mod processor;
pub mod raft_replicator;
pub mod reactor;
pub mod registry;
pub mod registry_task;
pub mod result_handler;
pub mod task;
pub mod ttl_monitor;
pub mod ttl_processor;

use std::sync::Arc;

use batata_core::service::distro::DistroMapper;

// Re-export common types
pub use active_scheduler::{ActiveCheckEvent, ActiveCheckNotifier, ActiveCheckScheduler};
pub use checker::{HealthCheckResult, HealthChecker};
pub use config::{HealthCheckConfig, HttpHealthParams, TcpHealthParams};
pub use configurer::{
    HealthCheckerConfig, HttpHealthCheckerConfig, MysqlHealthCheckerConfig, TcpHealthCheckerConfig,
};
pub use factory::HealthCheckerFactory;
pub use heartbeat::{ExpiredInstanceChecker, UnhealthyInstanceChecker};
pub use interceptor::HealthCheckInterceptorChain;
pub use processor::{
    HealthCheckProcessor, HealthCheckType, HttpHealthCheckProcessor, MysqlHealthCheckProcessor,
    NoneHealthCheckProcessor, TcpHealthCheckProcessor,
};
pub use reactor::HealthCheckReactor;
pub use registry::{
    CheckStatus, CheckType, InstanceCheckConfig, InstanceCheckRegistry, InstanceCheckStatus,
};
pub use task::HealthCheckTask;

/// Health check manager that coordinates all health check components
///
/// This struct manages the health check reactor, unhealthy instance checker,
/// expired instance checker, and the unified instance check registry.
/// In cluster mode, uses `DistroMapper`-based responsibility filtering so
/// only the responsible node executes health checks for ephemeral instances.
///
/// ## Replication
///
/// Mirrors upstream Nacos (`IpPortBasedClient.init()`):
///
/// * persistent instances (`ephemeral=false`) — TCP/HTTP/MySQL active probes
///   scheduled by [`ActiveCheckScheduler`], gated by `DistroMapper`
///   responsibility (`ip:port`), with health transitions published through
///   `RaftRequest::PersistentInstanceUpdate` (CP / authoritative on every node);
/// * ephemeral instances (`ephemeral=true`) — client heartbeat TTL only
///   (`UnhealthyInstanceChecker` / `ExpiredInstanceChecker` on the owning node),
///   no active probes.
///
/// The separate `HealthCheckStatusUpdate` / `HealthCheckTtlUpdate` Raft entries
/// (see `raft_replicator`) remain owned by the Consul facade's check registry.
/// `RaftNode`'s status-hook slot is single-owner, so Nacos does not write to it.
pub struct HealthCheckManager {
    reactor: Arc<HealthCheckReactor>,
    unhealthy_checker: UnhealthyInstanceChecker,
    expired_checker: ExpiredInstanceChecker,
    registry: Arc<InstanceCheckRegistry>,
    core_result_handler: Arc<result_handler::CoreResultHandler>,
    active_scheduler: ActiveCheckScheduler,
}

impl HealthCheckManager {
    /// Create a new health check manager.
    ///
    /// If `distro_mapper` and `local_address` are provided, cluster-aware
    /// responsibility filtering is enabled: only the node responsible for an
    /// instance (determined by consistent hashing) will execute health checks.
    /// Otherwise, all checks execute locally (standalone mode).
    pub fn new(
        naming_service: Arc<crate::service::NamingService>,
        config: Arc<HealthCheckConfig>,
        expire_enabled: bool,
        distro_mapper: Option<Arc<DistroMapper>>,
        local_address: Option<String>,
        raft_node: Option<Arc<batata_consistency::raft::RaftNode>>,
    ) -> Self {
        // Build the interceptor chain for the last-beat checkers.
        //
        // The last-beat checkers (Unhealthy/Expired) run on the *owning* node
        // — the node that received the registration/heartbeat — so they use a
        // heartbeat chain WITHOUT the distro responsibility interceptor. The
        // active health-check reactor (TCP/HTTP/MySQL, persistent instances)
        // keeps the full cluster chain with responsibility, set later in
        // `upgrade_to_cluster`.
        let heartbeat_chain = match (distro_mapper, local_address) {
            (Some(_), Some(_)) => Arc::new(HealthCheckInterceptorChain::cluster_heartbeat(
                config.clone(),
            )),
            _ => Arc::new(HealthCheckInterceptorChain::standalone(config.clone())),
        };

        let unhealthy_checker = UnhealthyInstanceChecker::new(
            naming_service.clone(),
            config.clone(),
            heartbeat_chain.clone(),
        );
        let expired_checker = ExpiredInstanceChecker::new(
            naming_service.clone(),
            config.clone(),
            expire_enabled,
            unhealthy_checker.heartbeat_map.clone(),
            heartbeat_chain,
        );
        let reactor = Arc::new(HealthCheckReactor::new(
            naming_service.clone(),
            config.clone(),
        ));
        reactor.set_raft_node(raft_node.clone());
        let core_handler = Arc::new(result_handler::CoreResultHandler::new(
            naming_service.clone(),
        ));
        let registry = Arc::new(InstanceCheckRegistry::new(
            core_handler.clone() as Arc<dyn batata_plugin::HealthCheckResultHandler>
        ));
        let active_scheduler =
            ActiveCheckScheduler::new(naming_service, reactor.clone(), raft_node, config);

        Self {
            reactor,
            unhealthy_checker,
            expired_checker,
            registry,
            core_result_handler: core_handler,
            active_scheduler,
        }
    }

    /// Get reference to the reactor
    pub fn reactor(&self) -> &HealthCheckReactor {
        &self.reactor
    }

    /// Get reference to the unhealthy instance checker
    pub fn unhealthy_checker(&self) -> &UnhealthyInstanceChecker {
        &self.unhealthy_checker
    }

    /// Get reference to the expired instance checker
    pub fn expired_checker(&self) -> &ExpiredInstanceChecker {
        &self.expired_checker
    }

    /// Get the instance check registry
    pub fn registry(&self) -> &Arc<InstanceCheckRegistry> {
        &self.registry
    }

    /// Upgrade the interceptor chain from standalone to cluster mode.
    ///
    /// Call this after `DistroProtocol` is created (i.e., after gRPC servers start)
    /// but **before** `start_health_checkers()` spawns the background tasks.
    ///
    /// This also sets the `DistroProtocol` on the result handler so that health
    /// state changes are propagated to cluster peers via Distro sync.
    pub fn upgrade_to_cluster(
        &self,
        config: Arc<HealthCheckConfig>,
        distro_mapper: Arc<DistroMapper>,
        local_address: String,
        distro_protocol: Arc<batata_core::service::distro::DistroProtocol>,
    ) {
        let heartbeat_chain = Arc::new(HealthCheckInterceptorChain::cluster_heartbeat(
            config.clone(),
        ));
        let reactor_chain = Arc::new(HealthCheckInterceptorChain::cluster(
            config,
            distro_mapper,
            local_address,
        ));
        self.unhealthy_checker
            .set_interceptor_chain(heartbeat_chain.clone());
        self.expired_checker
            .set_interceptor_chain(heartbeat_chain.clone());
        self.reactor.set_interceptor_chain(reactor_chain);

        // Enable Distro sync for health state change propagation
        self.core_result_handler
            .set_distro_protocol(distro_protocol);
    }

    /// Shared wake-up handle for the Raft apply hook to signal persistent
    /// instance create/delete events without waiting for the periodic tick.
    pub fn active_check_notifier(&self) -> ActiveCheckNotifier {
        self.active_scheduler.notifier()
    }

    /// Start the production active-health-check reconciler.
    pub async fn start_active_check_scheduler(&self) {
        self.active_scheduler.start().await;
    }

    /// Reconcile active health checks once (test / manual entry point).
    pub async fn reconcile_active_checks(&self) -> usize {
        self.active_scheduler.reconcile_once().await
    }

    /// Shutdown all health check components
    pub async fn shutdown(&self) {
        self.active_scheduler.stop();
        self.unhealthy_checker.stop();
        self.expired_checker.stop();
        self.reactor.shutdown().await;
    }
}

impl batata_common::HeartbeatService for HealthCheckManager {
    fn record_heartbeat(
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
        self.unhealthy_checker.record_heartbeat(
            namespace,
            group_name,
            service_name,
            ip,
            port,
            cluster_name,
            heartbeat_timeout,
            ip_delete_timeout,
            ephemeral,
        );
    }

    fn remove_heartbeat(
        &self,
        namespace: &str,
        group_name: &str,
        service_name: &str,
        ip: &str,
        port: i32,
        cluster_name: &str,
    ) {
        self.unhealthy_checker.remove_heartbeat(
            namespace,
            group_name,
            service_name,
            ip,
            port,
            cluster_name,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_manager_creation() {
        let naming_service = Arc::new(crate::service::NamingService::new());
        let config = Arc::new(HealthCheckConfig::default());
        let manager = HealthCheckManager::new(naming_service, config, true, None, None, None);

        assert_eq!(manager.reactor().get_active_task_count(), 0);
        assert_eq!(manager.unhealthy_checker().get_tracked_count(), 0);
        assert_eq!(manager.expired_checker().get_tracked_count(), 0);
    }
}
