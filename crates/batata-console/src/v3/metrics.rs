//! Prometheus metrics endpoint for observability.
//!
//! Exports application metrics in Prometheus text format.

// actix-web route macros (`#[get]`, `#[post]`, `#[delete]`, ...) expand to a
// struct that cannot carry a doc comment, which trips `missing_docs`. The
// generated struct is an internal implementation detail, so the lint is allowed
// for this module.
#![allow(missing_docs)]

use actix_web::{HttpResponse, Responder, Scope, get, web};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use batata_server_common::model::AppState;

/// Application metrics collector
#[derive(Default)]
pub struct Metrics {
    /// Total HTTP requests received
    pub http_requests_total: AtomicU64,
    /// Total gRPC requests received
    pub grpc_requests_total: AtomicU64,
    /// Config publish operations
    pub config_publish_total: AtomicU64,
    /// Config query operations
    pub config_query_total: AtomicU64,
    /// Config listen operations
    pub config_listen_total: AtomicU64,
    /// Config delete operations
    pub config_delete_total: AtomicU64,
    /// Service registration operations
    pub service_register_total: AtomicU64,
    /// Service deregistration operations
    pub service_deregister_total: AtomicU64,
    /// Service query operations
    pub service_query_total: AtomicU64,
    /// Service subscribe operations
    pub service_subscribe_total: AtomicU64,
    /// Heartbeat operations
    pub heartbeat_total: AtomicU64,
    /// Active connections count
    pub active_connections: AtomicU64,
    /// Active gRPC connections
    pub grpc_connections: AtomicU64,
    /// Total config count
    pub config_count: AtomicU64,
    /// Total service count
    pub service_count: AtomicU64,
    /// Total instance count
    pub instance_count: AtomicU64,
    /// Healthy instance count
    pub healthy_instance_count: AtomicU64,
    /// HTTP request latency sum (microseconds)
    pub http_latency_sum_us: AtomicU64,
    /// HTTP request count for latency
    pub http_latency_count: AtomicU64,
    /// HTTP error count
    pub http_errors_total: AtomicU64,
    /// gRPC error count
    pub grpc_errors_total: AtomicU64,
    /// Start time for uptime calculation
    start_time: Option<Instant>,
}

impl Metrics {
    /// Create a new [`Metrics`] collector with the start time set to now.
    pub fn new() -> Self {
        Self {
            start_time: Some(Instant::now()),
            ..Default::default()
        }
    }

    /// Increment the total HTTP request counter.
    pub fn inc_http_requests(&self) {
        self.http_requests_total.fetch_add(1, Ordering::Relaxed);
    }

    /// Increment the total gRPC request counter.
    pub fn inc_grpc_requests(&self) {
        self.grpc_requests_total.fetch_add(1, Ordering::Relaxed);
    }

    /// Increment the config publish operation counter.
    pub fn inc_config_publish(&self) {
        self.config_publish_total.fetch_add(1, Ordering::Relaxed);
    }

    /// Increment the config query operation counter.
    pub fn inc_config_query(&self) {
        self.config_query_total.fetch_add(1, Ordering::Relaxed);
    }

    /// Increment the config listen operation counter.
    pub fn inc_config_listen(&self) {
        self.config_listen_total.fetch_add(1, Ordering::Relaxed);
    }

    /// Increment the config delete operation counter.
    pub fn inc_config_delete(&self) {
        self.config_delete_total.fetch_add(1, Ordering::Relaxed);
    }

    /// Increment the service register operation counter.
    pub fn inc_service_register(&self) {
        self.service_register_total.fetch_add(1, Ordering::Relaxed);
    }

    /// Increment the service deregister operation counter.
    pub fn inc_service_deregister(&self) {
        self.service_deregister_total
            .fetch_add(1, Ordering::Relaxed);
    }

    /// Increment the service query operation counter.
    pub fn inc_service_query(&self) {
        self.service_query_total.fetch_add(1, Ordering::Relaxed);
    }

    /// Increment the service subscribe operation counter.
    pub fn inc_service_subscribe(&self) {
        self.service_subscribe_total.fetch_add(1, Ordering::Relaxed);
    }

    /// Increment the heartbeat operation counter.
    pub fn inc_heartbeat(&self) {
        self.heartbeat_total.fetch_add(1, Ordering::Relaxed);
    }

    /// Increment the active connections counter.
    pub fn inc_connections(&self) {
        self.active_connections.fetch_add(1, Ordering::Relaxed);
    }

    /// Decrement the active connections counter.
    pub fn dec_connections(&self) {
        self.active_connections.fetch_sub(1, Ordering::Relaxed);
    }

    /// Increment the active gRPC connections counter.
    pub fn inc_grpc_connections(&self) {
        self.grpc_connections.fetch_add(1, Ordering::Relaxed);
    }

    /// Decrement the active gRPC connections counter.
    pub fn dec_grpc_connections(&self) {
        self.grpc_connections.fetch_sub(1, Ordering::Relaxed);
    }

    /// Set the total config count gauge.
    pub fn set_config_count(&self, count: u64) {
        self.config_count.store(count, Ordering::Relaxed);
    }

    /// Set the total service count gauge.
    pub fn set_service_count(&self, count: u64) {
        self.service_count.store(count, Ordering::Relaxed);
    }

    /// Set the total and healthy instance count gauges.
    pub fn set_instance_count(&self, total: u64, healthy: u64) {
        self.instance_count.store(total, Ordering::Relaxed);
        self.healthy_instance_count
            .store(healthy, Ordering::Relaxed);
    }

    /// Record an HTTP request latency sample in microseconds.
    pub fn record_http_latency(&self, latency_us: u64) {
        self.http_latency_sum_us
            .fetch_add(latency_us, Ordering::Relaxed);
        self.http_latency_count.fetch_add(1, Ordering::Relaxed);
    }

    /// Increment the HTTP error counter.
    pub fn inc_http_errors(&self) {
        self.http_errors_total.fetch_add(1, Ordering::Relaxed);
    }

    /// Increment the gRPC error counter.
    pub fn inc_grpc_errors(&self) {
        self.grpc_errors_total.fetch_add(1, Ordering::Relaxed);
    }

    /// Return the uptime of the process in seconds.
    pub fn uptime_seconds(&self) -> u64 {
        self.start_time.map(|t| t.elapsed().as_secs()).unwrap_or(0)
    }

    /// Return the average HTTP request latency in milliseconds.
    pub fn avg_http_latency_ms(&self) -> f64 {
        let count = self.http_latency_count.load(Ordering::Relaxed);
        if count == 0 {
            return 0.0;
        }
        let sum = self.http_latency_sum_us.load(Ordering::Relaxed);
        (sum as f64 / count as f64) / 1000.0 // Convert us to ms
    }

    /// Format metrics in Prometheus text format
    pub fn to_prometheus_format(&self, cluster_size: usize, is_healthy: bool) -> String {
        let mut output = String::with_capacity(8192);

        // ========== HTTP Metrics ==========
        output
            .push_str("# HELP batata_http_requests_total Total number of HTTP requests received\n");
        output.push_str("# TYPE batata_http_requests_total counter\n");
        output.push_str(&format!(
            "batata_http_requests_total {}\n\n",
            self.http_requests_total.load(Ordering::Relaxed)
        ));

        output.push_str("# HELP batata_http_errors_total Total number of HTTP errors\n");
        output.push_str("# TYPE batata_http_errors_total counter\n");
        output.push_str(&format!(
            "batata_http_errors_total {}\n\n",
            self.http_errors_total.load(Ordering::Relaxed)
        ));

        output.push_str(
            "# HELP batata_http_request_latency_ms Average HTTP request latency in milliseconds\n",
        );
        output.push_str("# TYPE batata_http_request_latency_ms gauge\n");
        output.push_str(&format!(
            "batata_http_request_latency_ms {:.3}\n\n",
            self.avg_http_latency_ms()
        ));

        // ========== gRPC Metrics ==========
        output
            .push_str("# HELP batata_grpc_requests_total Total number of gRPC requests received\n");
        output.push_str("# TYPE batata_grpc_requests_total counter\n");
        output.push_str(&format!(
            "batata_grpc_requests_total {}\n\n",
            self.grpc_requests_total.load(Ordering::Relaxed)
        ));

        output.push_str("# HELP batata_grpc_errors_total Total number of gRPC errors\n");
        output.push_str("# TYPE batata_grpc_errors_total counter\n");
        output.push_str(&format!(
            "batata_grpc_errors_total {}\n\n",
            self.grpc_errors_total.load(Ordering::Relaxed)
        ));

        output.push_str("# HELP batata_grpc_connections Current number of gRPC connections\n");
        output.push_str("# TYPE batata_grpc_connections gauge\n");
        output.push_str(&format!(
            "batata_grpc_connections {}\n\n",
            self.grpc_connections.load(Ordering::Relaxed)
        ));

        // ========== Config Service Metrics ==========
        output.push_str(
            "# HELP batata_config_publish_total Total number of config publish operations\n",
        );
        output.push_str("# TYPE batata_config_publish_total counter\n");
        output.push_str(&format!(
            "batata_config_publish_total {}\n\n",
            self.config_publish_total.load(Ordering::Relaxed)
        ));

        output
            .push_str("# HELP batata_config_query_total Total number of config query operations\n");
        output.push_str("# TYPE batata_config_query_total counter\n");
        output.push_str(&format!(
            "batata_config_query_total {}\n\n",
            self.config_query_total.load(Ordering::Relaxed)
        ));

        output.push_str(
            "# HELP batata_config_listen_total Total number of config listen operations\n",
        );
        output.push_str("# TYPE batata_config_listen_total counter\n");
        output.push_str(&format!(
            "batata_config_listen_total {}\n\n",
            self.config_listen_total.load(Ordering::Relaxed)
        ));

        output.push_str(
            "# HELP batata_config_delete_total Total number of config delete operations\n",
        );
        output.push_str("# TYPE batata_config_delete_total counter\n");
        output.push_str(&format!(
            "batata_config_delete_total {}\n\n",
            self.config_delete_total.load(Ordering::Relaxed)
        ));

        output.push_str("# HELP batata_config_count Current number of configurations\n");
        output.push_str("# TYPE batata_config_count gauge\n");
        output.push_str(&format!(
            "batata_config_count {}\n\n",
            self.config_count.load(Ordering::Relaxed)
        ));

        // ========== Naming Service Metrics ==========
        output.push_str("# HELP batata_service_register_total Total number of service registration operations\n");
        output.push_str("# TYPE batata_service_register_total counter\n");
        output.push_str(&format!(
            "batata_service_register_total {}\n\n",
            self.service_register_total.load(Ordering::Relaxed)
        ));

        output.push_str("# HELP batata_service_deregister_total Total number of service deregistration operations\n");
        output.push_str("# TYPE batata_service_deregister_total counter\n");
        output.push_str(&format!(
            "batata_service_deregister_total {}\n\n",
            self.service_deregister_total.load(Ordering::Relaxed)
        ));

        output.push_str(
            "# HELP batata_service_query_total Total number of service query operations\n",
        );
        output.push_str("# TYPE batata_service_query_total counter\n");
        output.push_str(&format!(
            "batata_service_query_total {}\n\n",
            self.service_query_total.load(Ordering::Relaxed)
        ));

        output.push_str(
            "# HELP batata_service_subscribe_total Total number of service subscribe operations\n",
        );
        output.push_str("# TYPE batata_service_subscribe_total counter\n");
        output.push_str(&format!(
            "batata_service_subscribe_total {}\n\n",
            self.service_subscribe_total.load(Ordering::Relaxed)
        ));

        output.push_str("# HELP batata_heartbeat_total Total number of heartbeat operations\n");
        output.push_str("# TYPE batata_heartbeat_total counter\n");
        output.push_str(&format!(
            "batata_heartbeat_total {}\n\n",
            self.heartbeat_total.load(Ordering::Relaxed)
        ));

        output.push_str("# HELP batata_service_count Current number of services\n");
        output.push_str("# TYPE batata_service_count gauge\n");
        output.push_str(&format!(
            "batata_service_count {}\n\n",
            self.service_count.load(Ordering::Relaxed)
        ));

        output.push_str("# HELP batata_instance_count Current number of instances\n");
        output.push_str("# TYPE batata_instance_count gauge\n");
        output.push_str(&format!(
            "batata_instance_count {}\n\n",
            self.instance_count.load(Ordering::Relaxed)
        ));

        output
            .push_str("# HELP batata_healthy_instance_count Current number of healthy instances\n");
        output.push_str("# TYPE batata_healthy_instance_count gauge\n");
        output.push_str(&format!(
            "batata_healthy_instance_count {}\n\n",
            self.healthy_instance_count.load(Ordering::Relaxed)
        ));

        // ========== Connection Metrics ==========
        output.push_str(
            "# HELP batata_active_connections Current number of active HTTP connections\n",
        );
        output.push_str("# TYPE batata_active_connections gauge\n");
        output.push_str(&format!(
            "batata_active_connections {}\n\n",
            self.active_connections.load(Ordering::Relaxed)
        ));

        // ========== Cluster Metrics ==========
        output.push_str("# HELP batata_cluster_size Number of nodes in the cluster\n");
        output.push_str("# TYPE batata_cluster_size gauge\n");
        output.push_str(&format!("batata_cluster_size {}\n\n", cluster_size));

        output.push_str(
            "# HELP batata_healthy Whether the node is healthy (1=healthy, 0=unhealthy)\n",
        );
        output.push_str("# TYPE batata_healthy gauge\n");
        output.push_str(&format!(
            "batata_healthy {}\n\n",
            if is_healthy { 1 } else { 0 }
        ));

        // ========== Server Metrics ==========
        output
            .push_str("# HELP batata_uptime_seconds Number of seconds since the server started\n");
        output.push_str("# TYPE batata_uptime_seconds gauge\n");
        output.push_str(&format!(
            "batata_uptime_seconds {}\n",
            self.uptime_seconds()
        ));

        output
    }
}

/// Global metrics instance
pub static METRICS: std::sync::LazyLock<Arc<Metrics>> =
    std::sync::LazyLock::new(|| Arc::new(Metrics::new()));

/// Cluster gauge values for the Prometheus exposition endpoints.
///
/// A separated console has no `ClusterManager`: `DeploymentMode::Console`
/// builds `PersistenceContext::empty()`, which leaves `cluster_manager` as
/// `None`. Calling [`AppState::cluster_manager`] there would panic, and the
/// release profile uses `panic = "unwind"`, a handler panic still degrades
/// the scrape to a 500. Report an explicit "unknown" state instead: zero members and
/// not healthy, while keeping the endpoint parseable for Prometheus.
pub(super) fn cluster_snapshot(
    manager: Option<&Arc<dyn batata_common::ClusterManager>>,
) -> (usize, bool) {
    match manager {
        Some(cm) => (cm.member_count(), cm.is_cluster_healthy()),
        None => (0, false),
    }
}

#[get("")]
async fn metrics(data: web::Data<AppState>) -> impl Responder {
    let (cluster_size, is_healthy) = cluster_snapshot(data.try_cluster_manager());

    let body = METRICS.to_prometheus_format(cluster_size, is_healthy);

    HttpResponse::Ok()
        .content_type("text/plain; version=0.0.4; charset=utf-8")
        .body(body)
}

/// Register the metrics routes under `/metrics`.
pub fn routes() -> Scope {
    web::scope("/metrics").service(metrics)
}

#[cfg(test)]
mod tests {
    use super::*;
    use batata_common::{ClusterHealthSummary, ClusterManager, ExtendedMemberInfo};

    /// Minimal cluster manager for the non-degraded snapshot path.
    struct StubClusterManager;

    impl ClusterManager for StubClusterManager {
        fn is_standalone(&self) -> bool {
            false
        }
        fn is_leader(&self) -> bool {
            true
        }
        fn is_cluster_healthy(&self) -> bool {
            true
        }
        fn leader_address(&self) -> Option<String> {
            None
        }
        fn local_address(&self) -> &str {
            "127.0.0.1:8848"
        }
        fn member_count(&self) -> usize {
            3
        }
        fn all_members_extended(&self) -> Vec<ExtendedMemberInfo> {
            vec![]
        }
        fn healthy_members_extended(&self) -> Vec<ExtendedMemberInfo> {
            vec![]
        }
        fn get_member(&self, _address: &str) -> Option<ExtendedMemberInfo> {
            None
        }
        fn get_self_member(&self) -> ExtendedMemberInfo {
            unimplemented!("not used by cluster_snapshot")
        }
        fn health_summary(&self) -> ClusterHealthSummary {
            ClusterHealthSummary::default()
        }
        fn refresh_self(&self) {}
        fn is_self(&self, _address: &str) -> bool {
            false
        }
        fn update_member_state(&self, _address: &str, _state: &str) -> Result<String, String> {
            Ok("UP".to_string())
        }
    }

    /// A separated console has no `ClusterManager`. Reading it through the
    /// panicking accessor would abort the process in release builds.
    #[test]
    fn cluster_snapshot_without_manager_degrades_instead_of_panicking() {
        assert_eq!(cluster_snapshot(None), (0, false));
    }

    #[test]
    fn cluster_snapshot_reads_real_manager_when_present() {
        let cm: Arc<dyn ClusterManager> = Arc::new(StubClusterManager);
        assert_eq!(cluster_snapshot(Some(&cm)), (3, true));
    }

    #[test]
    fn test_metrics_increment() {
        let m = Metrics::new();

        m.inc_http_requests();
        m.inc_http_requests();
        m.inc_grpc_requests();
        m.inc_config_publish();
        m.inc_config_query();
        m.inc_config_listen();
        m.inc_service_register();
        m.inc_service_subscribe();
        m.inc_heartbeat();

        assert_eq!(m.http_requests_total.load(Ordering::Relaxed), 2);
        assert_eq!(m.grpc_requests_total.load(Ordering::Relaxed), 1);
        assert_eq!(m.config_publish_total.load(Ordering::Relaxed), 1);
        assert_eq!(m.config_listen_total.load(Ordering::Relaxed), 1);
        assert_eq!(m.heartbeat_total.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn test_metrics_connections() {
        let m = Metrics::new();

        m.inc_connections();
        m.inc_connections();
        assert_eq!(m.active_connections.load(Ordering::Relaxed), 2);

        m.dec_connections();
        assert_eq!(m.active_connections.load(Ordering::Relaxed), 1);

        m.inc_grpc_connections();
        m.inc_grpc_connections();
        assert_eq!(m.grpc_connections.load(Ordering::Relaxed), 2);

        m.dec_grpc_connections();
        assert_eq!(m.grpc_connections.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn test_metrics_gauges() {
        let m = Metrics::new();

        m.set_config_count(100);
        m.set_service_count(50);
        m.set_instance_count(200, 180);

        assert_eq!(m.config_count.load(Ordering::Relaxed), 100);
        assert_eq!(m.service_count.load(Ordering::Relaxed), 50);
        assert_eq!(m.instance_count.load(Ordering::Relaxed), 200);
        assert_eq!(m.healthy_instance_count.load(Ordering::Relaxed), 180);
    }

    #[test]
    fn test_metrics_latency() {
        let m = Metrics::new();

        m.record_http_latency(1000); // 1ms
        m.record_http_latency(2000); // 2ms
        m.record_http_latency(3000); // 3ms

        // Average should be 2ms
        let avg = m.avg_http_latency_ms();
        assert!((avg - 2.0).abs() < 0.001);
    }

    #[test]
    fn test_prometheus_format() {
        let m = Metrics::new();
        m.inc_http_requests();
        m.inc_config_publish();
        m.set_service_count(10);
        m.set_instance_count(50, 45);

        let output = m.to_prometheus_format(3, true);

        assert!(output.contains("batata_http_requests_total 1"));
        assert!(output.contains("batata_config_publish_total 1"));
        assert!(output.contains("batata_service_count 10"));
        assert!(output.contains("batata_instance_count 50"));
        assert!(output.contains("batata_healthy_instance_count 45"));
        assert!(output.contains("batata_cluster_size 3"));
        assert!(output.contains("batata_healthy 1"));
        assert!(output.contains("# TYPE batata_http_requests_total counter"));
        assert!(output.contains("# TYPE batata_service_count gauge"));
    }

    /// Freeze the entire hand-rolled console exposition. This endpoint owns
    /// its own `batata_*` stack with no labels, distinct from the `metrics`
    /// facade families used elsewhere; a rename, an added label, or a change
    /// to the metric set must fail here.
    #[test]
    fn test_prometheus_exposition_is_frozen() {
        // `Default` leaves `start_time` as None, so uptime_seconds() is 0 and
        // the whole exposition is deterministic.
        let m = Metrics::default();
        let output = m.to_prometheus_format(3, true);

        let expected = [
            "# HELP batata_http_requests_total Total number of HTTP requests received",
            "# TYPE batata_http_requests_total counter",
            "batata_http_requests_total 0",
            "",
            "# HELP batata_http_errors_total Total number of HTTP errors",
            "# TYPE batata_http_errors_total counter",
            "batata_http_errors_total 0",
            "",
            "# HELP batata_http_request_latency_ms Average HTTP request latency in milliseconds",
            "# TYPE batata_http_request_latency_ms gauge",
            "batata_http_request_latency_ms 0.000",
            "",
            "# HELP batata_grpc_requests_total Total number of gRPC requests received",
            "# TYPE batata_grpc_requests_total counter",
            "batata_grpc_requests_total 0",
            "",
            "# HELP batata_grpc_errors_total Total number of gRPC errors",
            "# TYPE batata_grpc_errors_total counter",
            "batata_grpc_errors_total 0",
            "",
            "# HELP batata_grpc_connections Current number of gRPC connections",
            "# TYPE batata_grpc_connections gauge",
            "batata_grpc_connections 0",
            "",
            "# HELP batata_config_publish_total Total number of config publish operations",
            "# TYPE batata_config_publish_total counter",
            "batata_config_publish_total 0",
            "",
            "# HELP batata_config_query_total Total number of config query operations",
            "# TYPE batata_config_query_total counter",
            "batata_config_query_total 0",
            "",
            "# HELP batata_config_listen_total Total number of config listen operations",
            "# TYPE batata_config_listen_total counter",
            "batata_config_listen_total 0",
            "",
            "# HELP batata_config_delete_total Total number of config delete operations",
            "# TYPE batata_config_delete_total counter",
            "batata_config_delete_total 0",
            "",
            "# HELP batata_config_count Current number of configurations",
            "# TYPE batata_config_count gauge",
            "batata_config_count 0",
            "",
            "# HELP batata_service_register_total Total number of service registration operations",
            "# TYPE batata_service_register_total counter",
            "batata_service_register_total 0",
            "",
            "# HELP batata_service_deregister_total Total number of service deregistration operations",
            "# TYPE batata_service_deregister_total counter",
            "batata_service_deregister_total 0",
            "",
            "# HELP batata_service_query_total Total number of service query operations",
            "# TYPE batata_service_query_total counter",
            "batata_service_query_total 0",
            "",
            "# HELP batata_service_subscribe_total Total number of service subscribe operations",
            "# TYPE batata_service_subscribe_total counter",
            "batata_service_subscribe_total 0",
            "",
            "# HELP batata_heartbeat_total Total number of heartbeat operations",
            "# TYPE batata_heartbeat_total counter",
            "batata_heartbeat_total 0",
            "",
            "# HELP batata_service_count Current number of services",
            "# TYPE batata_service_count gauge",
            "batata_service_count 0",
            "",
            "# HELP batata_instance_count Current number of instances",
            "# TYPE batata_instance_count gauge",
            "batata_instance_count 0",
            "",
            "# HELP batata_healthy_instance_count Current number of healthy instances",
            "# TYPE batata_healthy_instance_count gauge",
            "batata_healthy_instance_count 0",
            "",
            "# HELP batata_active_connections Current number of active HTTP connections",
            "# TYPE batata_active_connections gauge",
            "batata_active_connections 0",
            "",
            "# HELP batata_cluster_size Number of nodes in the cluster",
            "# TYPE batata_cluster_size gauge",
            "batata_cluster_size 3",
            "",
            "# HELP batata_healthy Whether the node is healthy (1=healthy, 0=unhealthy)",
            "# TYPE batata_healthy gauge",
            "batata_healthy 1",
            "",
            "# HELP batata_uptime_seconds Number of seconds since the server started",
            "# TYPE batata_uptime_seconds gauge",
            "batata_uptime_seconds 0",
        ]
        .join("\n");
        let expected = format!("{expected}\n");

        assert_eq!(output, expected, "console metric exposition changed");
    }
}
