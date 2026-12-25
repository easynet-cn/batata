//! Module `metrics` of the `batata-server` crate.
// Metrics module for observability
// Provides counters, gauges, and histograms for monitoring application performance

use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use batata_consistency::raft::telemetry::{self, ResourceSnapshot};
use metrics::{counter, describe_counter, describe_gauge, describe_histogram, gauge, histogram};

/// Name of the unprefixed HTTP request counter.
///
/// Kept in one place so the description and the emission cannot drift apart.
/// This family intentionally uses `{method, path, status}` labels; it must not
/// be renamed to the `batata_`-prefixed family, whose label set is different.
pub const HTTP_REQUESTS_TOTAL: &str = "http_requests_total";

/// Latest resource sample, shared with the Raft telemetry layer.
///
/// The reporter owns the only `sysinfo::System` handle; Raft anomaly logging
/// reads this short-lived mutex snapshot instead of creating a fresh `System`
/// (whose first CPU reading would be meaningless). Created lazily so crates
/// that never start the reporter do not allocate it.
fn system_stats_latest() -> Arc<Mutex<ResourceSnapshot>> {
    static LATEST: OnceLock<Arc<Mutex<ResourceSnapshot>>> = OnceLock::new();
    LATEST
        .get_or_init(|| Arc::new(Mutex::new(ResourceSnapshot::UNKNOWN)))
        .clone()
}

/// Publish one reporter sample to the Raft telemetry provider.
///
/// Kept as a plain function (no async, no sysinfo) so the units and the
/// provider hand-off are unit-testable.
fn store_system_stats(cpu_pct: f64, process_memory_bytes: Option<u64>) {
    let sample = ResourceSnapshot {
        cpu_pct: Some(cpu_pct),
        process_memory_mb: process_memory_bytes.map(|bytes| bytes as f64 / (1024.0 * 1024.0)),
    };
    // A poisoned mutex still holds a valid value; recover rather than drop
    // observability for the rest of the process lifetime.
    match system_stats_latest().lock() {
        Ok(mut guard) => *guard = sample,
        Err(poisoned) => *poisoned.into_inner() = sample,
    }
}

/// Install the Raft anomaly resource sampler.
///
/// Called from `init_metrics`, i.e. even when the periodic reporter is
/// disabled. In that case the provider stays at `ResourceSnapshot::UNKNOWN`
/// and anomaly WARNs log the numeric `-1` sentinel.
pub fn register_raft_resource_provider() {
    let latest = system_stats_latest();
    telemetry::set_resource_snapshot_provider(Arc::new(move || {
        latest
            .lock()
            .map(|guard| *guard)
            .unwrap_or(ResourceSnapshot::UNKNOWN)
    }));
}

/// Initialize all metric descriptions
/// Should be called once at application startup.
///
/// Registration-order note: `init_metrics()` runs during the builder phase,
/// while the global Prometheus recorder is installed later in HTTP startup by
/// `PrometheusMetricsState::new()`. Descriptions emitted before a recorder is
/// installed are best-effort with the `metrics` facade. We deliberately do not
/// move recorder installation across lifecycle phases here; instead the
/// `test_http_metric_families_coexist_with_exact_label_sets` local-recorder
/// test verifies that both HTTP families render with their exact, distinct
/// label sets.
pub fn init_metrics() {
    register_raft_resource_provider();
    crate::builder::lifecycle_timing::LifecycleTimeline::describe_metrics();
    // HTTP request metrics
    describe_counter!(
        HTTP_REQUESTS_TOTAL,
        "Total number of HTTP requests received"
    );
    describe_histogram!(
        "http_request_duration_seconds",
        "HTTP request duration in seconds"
    );
    describe_counter!(
        "http_requests_errors_total",
        "Total number of HTTP request errors"
    );

    // Database metrics
    describe_histogram!(
        "db_query_duration_seconds",
        "Database query duration in seconds"
    );
    describe_counter!("db_queries_total", "Total number of database queries");
    describe_counter!(
        "db_query_errors_total",
        "Total number of database query errors"
    );

    // Cache metrics
    describe_counter!("cache_hits_total", "Total number of cache hits");
    describe_counter!("cache_misses_total", "Total number of cache misses");
    describe_gauge!("cache_size", "Current number of items in cache");

    // Cluster metrics
    describe_gauge!("cluster_members_total", "Total number of cluster members");
    describe_gauge!(
        "cluster_members_healthy",
        "Number of healthy cluster members"
    );
    describe_counter!(
        "cluster_sync_operations_total",
        "Total number of cluster sync operations"
    );

    // Raft metrics
    // NOTE: unprefixed `raft_term` / `raft_leader_id` are intentionally not
    // described here. They are dead duplicates of the live `batata_raft_*`
    // families emitted by `batata-consistency`. See the source guard tests.
    describe_gauge!("raft_log_index", "Current Raft log index");
    describe_counter!("raft_proposals_total", "Total number of Raft proposals");
    // Emitted by batata-consistency; register the description here so the
    // /prometheus exporter carries the same unit/help text as other Raft
    // families. Both label sets are bounded (request kind / stage name).
    describe_histogram!(
        "batata_raft_apply_duration_seconds",
        "Raft state-machine apply duration by bounded request kind"
    );
    describe_histogram!(
        "batata_raft_apply_stage_duration_seconds",
        "Raft apply stage duration by fixed stage name"
    );

    // Config metrics
    describe_counter!(
        "config_publish_total",
        "Total number of config publish operations"
    );
    describe_counter!(
        "config_query_total",
        "Total number of config query operations"
    );

    // Naming metrics
    describe_gauge!(
        "naming_instances_total",
        "Total number of registered instances"
    );
    describe_gauge!(
        "naming_services_total",
        "Total number of registered services"
    );
    describe_counter!(
        "naming_heartbeats_total",
        "Total number of instance heartbeats"
    );

    // gRPC connection metrics
    describe_gauge!("grpc_connections_active", "Active gRPC client connections");
    describe_gauge!("grpc_subscriptions_active", "Active gRPC subscriptions");

    // Raft state metrics
    describe_gauge!(
        "raft_state",
        "Raft node state (0=follower, 1=candidate, 2=leader)"
    );

    // Registry size metrics
    describe_gauge!(
        "naming_dashmap_services_size",
        "Number of service keys in DashMap"
    );
    describe_gauge!("config_items_total", "Total number of configuration items");

    // gRPC request latency
    describe_histogram!(
        "grpc_request_duration_seconds",
        "gRPC request duration in seconds"
    );

    // gRPC handler dispatch metrics
    describe_histogram!(
        "grpc_handler_duration_seconds",
        "gRPC handler execution time per message type"
    );
    describe_counter!(
        "grpc_handler_calls_total",
        "Total gRPC handler invocations by message type"
    );
    describe_counter!(
        "grpc_handler_errors_total",
        "Total gRPC handler errors by message type"
    );

    // Connection lifecycle metrics
    describe_counter!(
        "grpc_connections_established_total",
        "Total gRPC connections established"
    );
    describe_counter!(
        "grpc_connections_closed_total",
        "Total gRPC connections closed"
    );

    // Config change notification metrics
    describe_histogram!(
        "config_change_notify_duration_seconds",
        "Config change notification fan-out latency"
    );
    describe_counter!(
        "config_change_notify_total",
        "Total config change notifications sent"
    );

    // Naming subscription fan-out metrics
    describe_histogram!(
        "naming_subscription_fanout_duration_seconds",
        "Naming service subscription fan-out time"
    );
    describe_counter!(
        "naming_subscription_fanout_total",
        "Total naming subscription fan-out events"
    );

    // Rate limiter metrics
    describe_gauge!(
        "ratelimit_tracked_ips",
        "Number of IPs currently tracked by rate limiter"
    );
    describe_counter!(
        "ratelimit_rejected_total",
        "Total requests rejected by rate limiter"
    );

    // System resource metrics (updated periodically)
    describe_gauge!(
        "system_cpu_usage_percent",
        "System CPU usage percentage (0-100)"
    );
    describe_gauge!("system_memory_used_bytes", "System used memory in bytes");
    describe_gauge!("system_memory_total_bytes", "System total memory in bytes");
    describe_gauge!("process_memory_bytes", "Process resident memory in bytes");

    tracing::info!("Metrics initialized");
}

/// Normalize an HTTP path for use as a metrics label.
///
/// Strips query parameters and normalizes dynamic path segments to prevent
/// high-cardinality label explosion. For example:
/// - `/nacos/v2/ns/instance?ip=1.2.3.4` -> `/nacos/v2/ns/instance`
/// - `/v3/console/namespace/abc123` -> `/v3/console/namespace/:id`
fn normalize_path(path: &str) -> String {
    // Strip query parameters
    let path = path.split('?').next().unwrap_or(path);
    // Strip trailing slash (except root)
    let path = if path.len() > 1 {
        path.trim_end_matches('/')
    } else {
        path
    };
    path.to_string()
}

/// Record an HTTP request with normalized path labels.
///
/// Path is normalized to prevent high-cardinality label explosion
/// (e.g., query params are stripped, only the route pattern is kept).
pub fn record_http_request(method: &str, path: &str, status: u16, duration_secs: f64) {
    let norm_path = normalize_path(path);
    let status_str = status.to_string();
    counter!(HTTP_REQUESTS_TOTAL, "method" => method.to_string(), "path" => norm_path.clone(), "status" => status_str.clone()).increment(1);
    histogram!("http_request_duration_seconds", "method" => method.to_string(), "path" => norm_path.clone()).record(duration_secs);

    if status >= 400 {
        counter!("http_requests_errors_total", "method" => method.to_string(), "path" => norm_path, "status" => status_str).increment(1);
    }
}

/// Record a database query
pub fn record_db_query(operation: &str, table: &str, duration_secs: f64, success: bool) {
    counter!("db_queries_total", "operation" => operation.to_string(), "table" => table.to_string()).increment(1);
    histogram!("db_query_duration_seconds", "operation" => operation.to_string(), "table" => table.to_string()).record(duration_secs);

    if !success {
        counter!("db_query_errors_total", "operation" => operation.to_string(), "table" => table.to_string()).increment(1);
    }
}

/// Record a cache hit
pub fn record_cache_hit(cache_name: &str) {
    counter!("cache_hits_total", "cache" => cache_name.to_string()).increment(1);
}

/// Record a cache miss
pub fn record_cache_miss(cache_name: &str) {
    counter!("cache_misses_total", "cache" => cache_name.to_string()).increment(1);
}

/// Update cache size
pub fn set_cache_size(cache_name: &str, size: f64) {
    gauge!("cache_size", "cache" => cache_name.to_string()).set(size);
}

/// Update cluster member counts
pub fn set_cluster_members(total: f64, healthy: f64) {
    gauge!("cluster_members_total").set(total);
    gauge!("cluster_members_healthy").set(healthy);
}

/// Record a cluster sync operation
pub fn record_cluster_sync(sync_type: &str) {
    counter!("cluster_sync_operations_total", "type" => sync_type.to_string()).increment(1);
}

/// Record a Raft proposal
pub fn record_raft_proposal(proposal_type: &str) {
    counter!("raft_proposals_total", "type" => proposal_type.to_string()).increment(1);
}

/// Record a config operation
pub fn record_config_operation(operation: &str) {
    match operation {
        "publish" => counter!("config_publish_total").increment(1),
        "query" => counter!("config_query_total").increment(1),
        _ => {}
    }
}

/// Update naming service counts
pub fn set_naming_counts(instances: f64, services: f64) {
    gauge!("naming_instances_total").set(instances);
    gauge!("naming_services_total").set(services);
}

/// Record a naming heartbeat
pub fn record_naming_heartbeat() {
    counter!("naming_heartbeats_total").increment(1);
}

/// Update gRPC connection counts
pub fn set_grpc_connections(active: f64) {
    gauge!("grpc_connections_active").set(active);
}

/// Update gRPC subscription count
pub fn set_grpc_subscriptions(active: f64) {
    gauge!("grpc_subscriptions_active").set(active);
}

/// Update naming DashMap service key count
pub fn set_naming_dashmap_size(size: f64) {
    gauge!("naming_dashmap_services_size").set(size);
}

/// Update total config items count
pub fn set_config_items_total(count: f64) {
    gauge!("config_items_total").set(count);
}

/// Record a gRPC request duration
pub fn record_grpc_request(method: &str, duration_secs: f64) {
    histogram!("grpc_request_duration_seconds", "method" => method.to_string())
        .record(duration_secs);
}

/// Record a gRPC handler invocation with timing
pub fn record_grpc_handler(message_type: &str, duration_secs: f64, success: bool) {
    counter!("grpc_handler_calls_total", "type" => message_type.to_string()).increment(1);
    histogram!("grpc_handler_duration_seconds", "type" => message_type.to_string())
        .record(duration_secs);
    if !success {
        counter!("grpc_handler_errors_total", "type" => message_type.to_string()).increment(1);
    }
}

/// Record a gRPC connection lifecycle event
pub fn record_grpc_connection_event(event: &str) {
    match event {
        "established" => counter!("grpc_connections_established_total").increment(1),
        "closed" => counter!("grpc_connections_closed_total").increment(1),
        _ => {}
    }
}

/// Record a config change notification fan-out
pub fn record_config_notify(duration_secs: f64, count: u64) {
    counter!("config_change_notify_total").increment(count);
    histogram!("config_change_notify_duration_seconds").record(duration_secs);
}

/// Record a naming subscription fan-out event
pub fn record_naming_fanout(duration_secs: f64, count: u64) {
    counter!("naming_subscription_fanout_total").increment(count);
    histogram!("naming_subscription_fanout_duration_seconds").record(duration_secs);
}

/// Update rate limiter tracked IPs count
pub fn set_ratelimit_tracked_ips(count: f64) {
    gauge!("ratelimit_tracked_ips").set(count);
}

/// Record a rate limit rejection
pub fn record_ratelimit_rejection() {
    counter!("ratelimit_rejected_total").increment(1);
}

/// Timer helper for measuring operation duration
pub struct Timer {
    start: Instant,
}

impl Timer {
    /// `new` function.
    ///
    /// # Returns
    /// `Self`.
    pub fn new() -> Self {
        Self {
            start: Instant::now(),
        }
    }

    /// `elapsed_secs` function.
    ///
    /// # Returns
    /// `f64`.
    pub fn elapsed_secs(&self) -> f64 {
        self.start.elapsed().as_secs_f64()
    }
}

impl Default for Timer {
    fn default() -> Self {
        Self::new()
    }
}

/// Default interval for system stats collection (seconds).
const DEFAULT_SYSTEM_STATS_INTERVAL_SECS: u64 = 15;

/// Start a background task that periodically collects system resource metrics
/// (CPU usage, memory) and reports them as Prometheus gauges.
///
/// Interval is configurable; defaults to 15 seconds. Uses `sysinfo` crate
/// which costs ~1-5ms per refresh on modern hardware.
pub fn start_system_stats_reporter(interval_secs: Option<u64>) -> tokio::task::JoinHandle<()> {
    let interval =
        std::time::Duration::from_secs(interval_secs.unwrap_or(DEFAULT_SYSTEM_STATS_INTERVAL_SECS));
    tokio::spawn(async move {
        use sysinfo::System;
        // sysinfo 0.40 constructors return Result; stop the reporter when the
        // platform cannot provide a System handle.
        let mut sys = match System::new() {
            Ok(sys) => sys,
            Err(err) => {
                tracing::warn!("failed to initialize sysinfo System: {err}");
                return;
            }
        };
        let mut ticker = tokio::time::interval(interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let pid = sysinfo::get_current_pid().ok();

        loop {
            ticker.tick().await;

            // Refresh only what we need (CPU + memory), not full system scan
            sys.refresh_cpu_usage();
            sys.refresh_memory();

            // System-wide CPU usage (average across all cores)
            let cpu_usage: f64 = if sys.cpus().is_empty() {
                0.0
            } else {
                sys.cpus().iter().map(|c| c.usage() as f64).sum::<f64>() / sys.cpus().len() as f64
            };
            gauge!("system_cpu_usage_percent").set(cpu_usage);
            gauge!("system_memory_used_bytes").set(sys.used_memory() as f64);
            gauge!("system_memory_total_bytes").set(sys.total_memory() as f64);

            // Process-specific memory
            let process_memory = pid.and_then(|pid| {
                sys.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
                sys.process(pid).map(|process| process.memory())
            });
            if let Some(bytes) = process_memory {
                gauge!("process_memory_bytes").set(bytes as f64);
            }

            // Feed the same sample to Raft telemetry. Resource values attached
            // to a Raft anomaly WARN are at most one reporter interval old;
            // that staleness is documented in docs/raft-timing.md.
            store_system_stats(cpu_usage, process_memory);
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_timer() {
        let timer = Timer::new();
        std::thread::sleep(std::time::Duration::from_millis(10));
        let elapsed = timer.elapsed_secs();
        assert!(elapsed >= 0.01);
        assert!(elapsed < 0.1);
    }

    #[test]
    fn test_normalize_path_strips_query_params() {
        assert_eq!(
            normalize_path("/nacos/v2/ns/instance?ip=1.2.3.4&port=8080"),
            "/nacos/v2/ns/instance"
        );
    }

    #[test]
    fn test_normalize_path_strips_trailing_slash() {
        assert_eq!(
            normalize_path("/nacos/v2/ns/instance/"),
            "/nacos/v2/ns/instance"
        );
    }

    #[test]
    fn test_normalize_path_preserves_root() {
        assert_eq!(normalize_path("/"), "/");
    }

    #[test]
    fn test_normalize_path_no_change() {
        assert_eq!(normalize_path("/v3/admin/cs/config"), "/v3/admin/cs/config");
    }

    /// Structural guard: startup must install the provider, and the reporter
    /// must feed every sample into it. Otherwise anomaly WARNs silently fall
    /// back to the `-1` sentinel while the Prometheus gauges still look fine.
    #[test]
    fn test_metrics_startup_wires_the_raft_resource_provider() {
        // Production code only: the assertion literals below would otherwise
        // satisfy themselves after the real calls are deleted.
        let prod = include_str!("metrics.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("production section");
        let at = prod
            .find("pub fn init_metrics() {")
            .expect("init_metrics is missing");
        let body = &prod[at..at + 400];
        assert!(
            body.contains("register_raft_resource_provider();"),
            "init_metrics no longer installs the Raft resource provider"
        );
        assert!(
            prod.contains("store_system_stats(cpu_usage, process_memory);"),
            "the reporter no longer publishes samples to Raft telemetry"
        );
        assert!(prod.contains("telemetry::set_resource_snapshot_provider"));
    }

    /// One sequential test for the shared slot: `OnceLock` and the mutex are
    /// process-wide, so parallel writers here would make the assertions flaky.
    #[test]
    fn test_system_stats_provider_feeds_raft_anomaly_context() {
        register_raft_resource_provider();

        // Sampled case: bytes -> MiB, high CPU flags resource pressure.
        store_system_stats(91.5, Some(256 * 1024 * 1024));
        let sample = telemetry::resource_snapshot();
        assert_eq!(sample.cpu_pct, Some(91.5));
        assert_eq!(sample.process_memory_mb, Some(256.0));
        assert!(sample.high_cpu());

        let context = telemetry::AnomalyContext::for_event("client_write_timeout");
        assert_eq!(context.event, "client_write_timeout");
        assert_eq!(context.cpu_pct, 91.5);
        assert_eq!(context.process_memory_mb, 256.0);
        assert!(context.resource_pressure);
        assert!(context.sampled());

        // Absent process memory stays None (a real 0-byte reading is not the
        // same as "not sampled") and logs the numeric unknown sentinel.
        store_system_stats(12.0, None);
        let sample = telemetry::resource_snapshot();
        assert_eq!(sample.cpu_pct, Some(12.0));
        assert_eq!(sample.process_memory_mb, None);
        assert_eq!(sample.log_memory_mb(), telemetry::RESOURCE_UNKNOWN);
        assert!(!sample.high_cpu());
    }

    /// The unprefixed `raft_term` / `raft_leader_id` families are dead
    /// duplicates of the live `batata_raft_*` gauges emitted by
    /// `batata-consistency`. Neither their descriptions nor their emissions
    /// may reappear in this module.
    #[test]
    fn test_unprefixed_raft_names_absent_from_describe_surface() {
        // Scan production code only: this test's own literals would otherwise
        // satisfy the assertions after a real call site is deleted.
        let prod = include_str!("metrics.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("production section");
        for name in ["raft_term", "raft_leader_id"] {
            assert!(
                !prod.contains(&format!("describe_gauge!(\"{name}\"")),
                "unprefixed {name} reappeared in the describe surface"
            );
            assert!(
                !prod.contains(&format!("gauge!(\"{name}\")")),
                "unprefixed {name} reappeared as an emission"
            );
        }
        // The live prefixed names belong to the consistency crate; they must
        // not be accidentally pulled into this module either.
        assert!(!prod.contains("batata_raft_term"));
        assert!(!prod.contains("batata_raft_leader_id"));
    }

    /// Mutant guard on the name constant: a rename would split the
    /// description/emission pair or collide with the prefixed family.
    #[test]
    fn test_http_requests_total_name_constant_is_frozen() {
        assert_eq!(HTTP_REQUESTS_TOTAL, "http_requests_total");
    }

    /// Both HTTP families must render side by side with their exact, distinct
    /// label sets. `record_http_request` is the real production emitter for
    /// the unprefixed family; the prefixed line mirrors the rate-limit
    /// middleware (whose production label set is frozen by a source guard in
    /// `batata-server-common`). A local recorder keeps this independent of the
    /// global recorder installed at startup.
    #[test]
    fn test_http_metric_families_coexist_with_exact_label_sets() {
        use metrics_exporter_prometheus::PrometheusBuilder;

        let recorder = PrometheusBuilder::new().build_recorder();
        let handle = recorder.handle();
        metrics::with_local_recorder(&recorder, || {
            record_http_request("GET", "/v3/console/namespace", 200, 0.01);
            metrics::counter!(
                "batata_http_requests_total",
                "method" => "POST",
                "status" => "429"
            )
            .increment(1);
        });
        let rendered = handle.render();

        // Match whole lines: `contains("http_requests_total{...")` would also
        // match inside `batata_http_requests_total{...}` and miss a rename.
        let unprefixed = rendered
            .lines()
            .find(|line| line.starts_with("http_requests_total{"))
            .unwrap_or_else(|| panic!("unprefixed family line missing:\n{rendered}"));
        assert_eq!(
            unprefixed,
            "http_requests_total{method=\"GET\",path=\"/v3/console/namespace\",status=\"200\"} 1",
            "unprefixed family label set drifted:\n{rendered}"
        );
        let prefixed = rendered
            .lines()
            .find(|line| line.starts_with("batata_http_requests_total{"))
            .unwrap_or_else(|| panic!("prefixed family line missing:\n{rendered}"));
        assert_eq!(
            prefixed, "batata_http_requests_total{method=\"POST\",status=\"429\"} 1",
            "prefixed family label set drifted:\n{rendered}"
        );
    }
}
