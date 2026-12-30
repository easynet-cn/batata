//! Deregister Monitor - background task that reaps instances stuck in Critical state
//!
//! Scans all checks periodically and deregisters instances that have been Critical
//! longer than their configured deregister_critical_after duration.
//!
//! Uses the registry's HealthCheckResultHandler for deregistration,
//! so the result handler (e.g. CoreResultHandler) removes from the appropriate store.

use std::sync::Arc;

use tracing::{info, warn};

use super::registry::{CheckStatus, InstanceCheckRegistry};

/// Background monitor that auto-deregisters instances in prolonged Critical state
pub struct DeregisterMonitor {
    registry: Arc<InstanceCheckRegistry>,
    interval_secs: u64,
}

impl DeregisterMonitor {
    /// Create a new deregister monitor
    pub fn new(registry: Arc<InstanceCheckRegistry>, interval_secs: u64) -> Self {
        Self {
            registry,
            interval_secs,
        }
    }

    /// Start the monitor loop (runs forever)
    pub async fn start(&self) {
        info!(
            "Deregister monitor started with interval: {}s",
            self.interval_secs
        );
        let mut interval =
            tokio::time::interval(tokio::time::Duration::from_secs(self.interval_secs));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            interval.tick().await;
            self.reap_critical_instances();
        }
    }

    /// Scan for instances that should be auto-deregistered.
    ///
    /// Exposed so callers (and tests) can drive a sweep deterministically
    /// instead of waiting for the background interval to fire.
    pub fn reap_critical_instances(&self) {
        let now = current_timestamp_ms();

        // Visit only Critical checks in place (no deep clone of every
        // config/status). Collect the minimal data for checks that actually
        // need reaping; the deregistration mutations are deferred until the
        // visit finishes so no DashMap read guard is held while the registry
        // is mutated (which would self-deadlock).
        let mut targets: Vec<(String, i64, i64)> = Vec::new();
        self.registry
            .for_each_check_with_status(&CheckStatus::Critical, |config, status| {
                // A check with no owning service (Consul node-level checks) has
                // nothing to deregister. Upstream `Agent.reapServicesInternal`
                // skips these too (`if serviceID.ID == "" { continue }`); without
                // the guard the result handler falls back to IP:Port matching and
                // can remove an unrelated service that happens to share the
                // address.
                if config.service_name.is_empty() {
                    return;
                }

                // Only process checks with deregister_critical_after configured
                let deregister_after = match config.deregister_critical_after {
                    Some(d) => d,
                    None => return,
                };

                // Check if the instance has been Critical long enough
                let critical_since = match status.critical_since {
                    Some(t) => t,
                    None => return,
                };

                let critical_duration_ms = now - critical_since;
                let threshold_ms = deregister_after.as_millis() as i64;

                if critical_duration_ms >= threshold_ms {
                    targets.push((config.registry_key(), critical_duration_ms, threshold_ms));
                }
            });

        for (check_key, critical_duration_ms, threshold_ms) in targets {
            // Re-read only the config we act on (cheap, and node-qualified key
            // safe). Skip if it was already removed by an earlier target.
            let config = match self.registry.get_check_config(&check_key) {
                Some(c) => c,
                None => continue,
            };

            warn!(
                "Auto-deregistering instance for check {}: critical for {}ms (threshold: {}ms)",
                config.check_id, critical_duration_ms, threshold_ms
            );

            // Deregister via result handler
            self.registry.result_handler().on_deregister(
                &config.check_id,
                &config.namespace,
                &config.group_name,
                &config.service_name,
                &config.ip,
                config.port,
                &config.cluster_name,
            );

            // Deregister all checks for this instance
            let instance_key = super::registry::build_instance_key(
                &config.namespace,
                &config.group_name,
                &config.service_name,
                &config.ip,
                config.port,
                &config.cluster_name,
            );
            self.registry.deregister_all_instance_checks(&instance_key);

            info!(
                "Auto-deregistered instance {}:{} from {}/{}/{}",
                config.ip, config.port, config.namespace, config.group_name, config.service_name
            );
        }
    }
}

fn current_timestamp_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

#[cfg(test)]
mod tests {
    use super::super::registry::*;
    use super::*;
    use crate::model::Instance;
    use crate::service::NamingService;
    use std::time::Duration;

    fn create_test_components() -> (Arc<NamingService>, Arc<InstanceCheckRegistry>) {
        let naming_service = Arc::new(NamingService::new());
        let registry = Arc::new(InstanceCheckRegistry::with_naming_service(
            naming_service.clone(),
        ));
        (naming_service, registry)
    }

    fn create_check_config(
        check_id: &str,
        deregister_after: Option<Duration>,
    ) -> InstanceCheckConfig {
        InstanceCheckConfig {
            check_id: check_id.to_string(),
            name: format!("Check {}", check_id),
            check_type: CheckType::Tcp,
            namespace: "public".to_string(),
            group_name: "DEFAULT_GROUP".to_string(),
            service_name: "test-svc".to_string(),
            ip: "10.0.0.1".to_string(),
            port: 8080,
            cluster_name: "DEFAULT".to_string(),
            http_url: None,
            tls_skip_verify: false,
            tcp_addr: None,
            grpc_addr: None,
            db_url: None,
            script: None,
            args: None,
            docker_container_id: None,
            interval: Duration::from_secs(10),
            timeout: Duration::from_secs(5),
            wire_timeout: None,
            ttl: None,
            success_before_passing: 0,
            failures_before_critical: 0,
            deregister_critical_after: deregister_after,
            initial_status: CheckStatus::Passing,
            notes: String::new(),
            service_tags: vec![],
            node: String::new(),
        }
    }

    #[tokio::test]
    async fn test_reap_skips_checks_without_deregister_config() {
        let (naming_service, registry) = create_test_components();
        let monitor = DeregisterMonitor::new(registry.clone(), 30);

        let instance = Instance {
            ip: "10.0.0.1".to_string(),
            port: 8080,
            cluster_name: "DEFAULT".to_string(),
            service_name: "test-svc".to_string(),
            healthy: true,
            enabled: true,
            ephemeral: false,
            ..Default::default()
        };
        naming_service.register_instance("public", "DEFAULT_GROUP", "test-svc", instance);

        let config = create_check_config("no-deregister", None);
        registry.register_check(config);

        registry
            .ttl_update(
                "no-deregister",
                CheckStatus::Critical,
                Some("failed".to_string()),
            )
            .await;

        monitor.reap_critical_instances();

        let instances =
            naming_service.get_instances("public", "DEFAULT_GROUP", "test-svc", "", false);
        assert_eq!(instances.len(), 1);
    }

    #[tokio::test]
    async fn test_reap_deregisters_after_threshold() {
        let (naming_service, registry) = create_test_components();
        let monitor = DeregisterMonitor::new(registry.clone(), 30);

        let instance = Instance {
            ip: "10.0.0.2".to_string(),
            port: 9090,
            cluster_name: "DEFAULT".to_string(),
            service_name: "test-svc".to_string(),
            healthy: true,
            enabled: true,
            ephemeral: false,
            ..Default::default()
        };
        naming_service.register_instance("public", "DEFAULT_GROUP", "test-svc", instance);

        let mut config = create_check_config("auto-deregister", Some(Duration::from_millis(1)));
        config.ip = "10.0.0.2".to_string();
        config.port = 9090;
        config.initial_status = CheckStatus::Critical;
        registry.register_check(config);

        registry
            .ttl_update(
                "auto-deregister",
                CheckStatus::Critical,
                Some("failed".to_string()),
            )
            .await;

        std::thread::sleep(Duration::from_millis(10));

        monitor.reap_critical_instances();

        let instances =
            naming_service.get_instances("public", "DEFAULT_GROUP", "test-svc", "", false);
        assert_eq!(instances.len(), 0);

        assert!(registry.get_check("auto-deregister").is_none());
    }

    #[tokio::test]
    async fn test_reap_preserves_recently_critical() {
        let (naming_service, registry) = create_test_components();
        let monitor = DeregisterMonitor::new(registry.clone(), 30);

        let instance = Instance {
            ip: "10.0.0.3".to_string(),
            port: 7070,
            cluster_name: "DEFAULT".to_string(),
            service_name: "test-svc".to_string(),
            healthy: true,
            enabled: true,
            ephemeral: false,
            ..Default::default()
        };
        naming_service.register_instance("public", "DEFAULT_GROUP", "test-svc", instance);

        let mut config = create_check_config("recent-critical", Some(Duration::from_secs(3600)));
        config.ip = "10.0.0.3".to_string();
        config.port = 7070;
        registry.register_check(config);

        registry
            .ttl_update(
                "recent-critical",
                CheckStatus::Critical,
                Some("just failed".to_string()),
            )
            .await;

        monitor.reap_critical_instances();

        let instances =
            naming_service.get_instances("public", "DEFAULT_GROUP", "test-svc", "", false);
        assert_eq!(instances.len(), 1);
    }
}
