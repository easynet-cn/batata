//! TTL Monitor - background task that scans all TTL checks for expiration
//!
//! Runs every second and marks expired TTL checks as Critical.

use std::sync::Arc;

use tracing::{debug, warn};

use super::registry::{CheckStatus, CheckType, InstanceCheckRegistry};
use super::ttl_processor::TtlHealthCheckProcessor;

/// Background monitor that detects expired TTL checks
pub struct TtlMonitor {
    registry: Arc<InstanceCheckRegistry>,
    interval_secs: u64,
}

impl TtlMonitor {
    /// Create a new TTL monitor
    pub fn new(registry: Arc<InstanceCheckRegistry>) -> Self {
        Self {
            registry,
            interval_secs: 5,
        }
    }

    /// Create a new TTL monitor with custom interval
    pub fn with_interval(registry: Arc<InstanceCheckRegistry>, interval_secs: u64) -> Self {
        Self {
            registry,
            interval_secs,
        }
    }

    /// Start the monitor loop (runs forever)
    pub async fn start(&self) {
        tracing::info!("TTL monitor started (interval: {}s)", self.interval_secs);
        let mut interval =
            tokio::time::interval(tokio::time::Duration::from_secs(self.interval_secs));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            interval.tick().await;
            self.run_once().await;
        }
    }

    /// Run a single scan pass.
    ///
    /// Exposed so callers (and tests) can drive the sweep deterministically
    /// instead of waiting for the background interval to fire.
    pub async fn run_once(&self) {
        self.scan_expired_ttl_checks().await;
    }

    /// Scan all checks and mark expired TTL checks as Critical
    async fn scan_expired_ttl_checks(&self) {
        // Visit the registry in place (no deep clone of every config/status).
        // Only the few checks that actually expired are collected, and the
        // async `ttl_update` calls are deferred until after the visit so no
        // DashMap read guard is held across an `.await`.
        let mut expired: Vec<(String, i64, u128)> = Vec::new();
        self.registry.for_each_check(|config, status| {
            // Only process TTL checks
            if config.check_type != CheckType::Ttl {
                return;
            }

            // Skip checks already in Critical state
            if status.status == CheckStatus::Critical {
                return;
            }

            // Check if TTL has expired
            if let Some(ttl) = config.ttl
                && TtlHealthCheckProcessor::check_expiration(status, ttl)
            {
                // `registry_key()` (not `check_id`): the registry is keyed by
                // the node-qualified id, so passing the bare id would silently
                // target nothing for checks that carry a node.
                expired.push((
                    config.registry_key(),
                    current_timestamp_ms() - status.last_updated,
                    ttl.as_millis(),
                ));
            }
        });

        for (check_key, last_updated_ms_ago, ttl_ms) in expired {
            warn!(
                "TTL expired for check {}: last_updated={}ms ago, ttl={}ms",
                check_key, last_updated_ms_ago, ttl_ms
            );
            self.registry
                .ttl_update(
                    &check_key,
                    CheckStatus::Critical,
                    Some("TTL expired".to_string()),
                )
                .await;
            debug!(
                "Marked check {} as Critical due to TTL expiration",
                check_key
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
    use crate::service::NamingService;
    use std::time::Duration;

    fn create_registry() -> Arc<InstanceCheckRegistry> {
        let naming_service = Arc::new(NamingService::new());
        Arc::new(InstanceCheckRegistry::with_naming_service(naming_service))
    }

    fn create_ttl_check_config(check_id: &str, ttl_secs: u64) -> InstanceCheckConfig {
        InstanceCheckConfig {
            check_id: check_id.to_string(),
            name: format!("TTL check {}", check_id),
            check_type: CheckType::Ttl,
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
            ttl: Some(Duration::from_secs(ttl_secs)),
            success_before_passing: 0,
            failures_before_critical: 0,
            deregister_critical_after: None,
            initial_status: CheckStatus::Passing,
            notes: String::new(),
            service_tags: vec![],
            node: String::new(),
        }
    }

    #[tokio::test]
    async fn test_ttl_monitor_skips_non_ttl_checks() {
        let registry = create_registry();
        let monitor = TtlMonitor::new(registry.clone());

        // Register a TCP check (not TTL)
        let mut config = create_ttl_check_config("tcp-check", 5);
        config.check_type = CheckType::Tcp;
        registry.register_check(config);

        // Scan should not affect TCP checks
        monitor.scan_expired_ttl_checks().await;

        let (_, status) = registry.get_check("tcp-check").unwrap();
        assert_eq!(
            status.status,
            CheckStatus::Passing,
            "TCP check should not be affected by TTL monitor"
        );
    }

    #[tokio::test]
    async fn test_ttl_monitor_skips_already_critical() {
        let registry = create_registry();
        let monitor = TtlMonitor::new(registry.clone());

        // Register a TTL check and make it critical
        let config = create_ttl_check_config("ttl-critical", 1);
        registry.register_check(config);
        registry
            .ttl_update(
                "ttl-critical",
                CheckStatus::Critical,
                Some("already critical".to_string()),
            )
            .await;

        // Scan should skip already-critical checks (no double update)
        monitor.scan_expired_ttl_checks().await;

        let (_, status) = registry.get_check("ttl-critical").unwrap();
        assert_eq!(status.status, CheckStatus::Critical);
        // Output should remain the original, not "TTL expired"
        assert_eq!(status.output, "already critical");
    }

    #[tokio::test]
    async fn test_ttl_monitor_detects_expired_check() {
        let registry = create_registry();
        let monitor = TtlMonitor::new(registry.clone());

        // Register a TTL check with very short TTL (1ms)
        let config = create_ttl_check_config("ttl-expire", 0);
        // TTL of 0 seconds = immediate expiration
        let mut config = config;
        config.ttl = Some(Duration::from_millis(1));
        registry.register_check(config);

        // Wait to ensure TTL expires
        std::thread::sleep(Duration::from_millis(10));

        // Scan should detect the expired check
        monitor.scan_expired_ttl_checks().await;

        let (_, status) = registry.get_check("ttl-expire").unwrap();
        assert_eq!(
            status.status,
            CheckStatus::Critical,
            "Expired TTL check should be marked Critical"
        );
        assert!(
            status.output.contains("TTL expired"),
            "Output should mention TTL expired"
        );
    }

    #[tokio::test]
    async fn test_ttl_monitor_preserves_fresh_check() {
        let registry = create_registry();
        let monitor = TtlMonitor::new(registry.clone());

        // Register a TTL check with long TTL
        let config = create_ttl_check_config("ttl-fresh", 3600);
        registry.register_check(config);

        // Scan should not affect fresh checks
        monitor.scan_expired_ttl_checks().await;

        let (_, status) = registry.get_check("ttl-fresh").unwrap();
        assert_eq!(
            status.status,
            CheckStatus::Passing,
            "Fresh TTL check should remain Passing"
        );
    }

    #[tokio::test]
    async fn test_ttl_monitor_renewed_check_stays_passing() {
        let registry = create_registry();
        let monitor = TtlMonitor::new(registry.clone());

        // Register a TTL check with 2s TTL
        let config = create_ttl_check_config("ttl-renewed", 2);
        registry.register_check(config);

        // Renew it
        registry
            .ttl_update(
                "ttl-renewed",
                CheckStatus::Passing,
                Some("renewed".to_string()),
            )
            .await;

        // Scan should not expire it
        monitor.scan_expired_ttl_checks().await;

        let (_, status) = registry.get_check("ttl-renewed").unwrap();
        assert_eq!(
            status.status,
            CheckStatus::Passing,
            "Renewed check should stay Passing"
        );
    }
}
