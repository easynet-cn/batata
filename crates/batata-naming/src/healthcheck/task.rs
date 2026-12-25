//! Health check task for individual instances
//!
//! This module provides the health check task that manages
//! health checking for a single instance, including:
//! - Adaptive check interval (based on response time)
//! - Failure threshold tracking
//! - Health status updates

use super::config::HealthCheckConfig;
use super::processor::{HealthCheckProcessor, HealthCheckResult, HealthCheckType};
use crate::model::Instance;
use crate::service::{ClusterConfig, NamingService, build_instance_key_parts};
use batata_common::datetime::DateTimeExt;
use batata_consistency::raft::request::PersistentInstanceUpdatePayload;
use batata_consistency::raft::{RaftNode, RaftRequest};
use std::sync::Arc;
use std::time::Duration;
use tracing::{debug, info, warn};

/// Lower bound for normalized check time (2 seconds, matches Nacos)
const LOWER_CHECK_RT: u64 = 2000;

/// Health check task for a single instance
#[derive(Clone)]
pub struct HealthCheckTask {
    /// Instance to check
    instance: Instance,

    /// Service namespace
    namespace: String,

    /// Service group name
    group_name: String,

    /// Service name
    service_name: String,

    /// Cluster configuration
    cluster_config: ClusterConfig,

    /// Health check configuration
    config: Arc<HealthCheckConfig>,

    /// Naming service for updating health status
    naming_service: Arc<NamingService>,

    /// Raft node for authoritative persistent-instance health updates.
    /// Mirrors upstream `PersistentHealthStatusSynchronizer`, which routes
    /// `HealthCheckTaskV2` results through `PersistentClientOperationServiceImpl`
    /// (CP / Raft) rather than mutating local state directly.
    raft_node: Option<Arc<RaftNode>>,

    /// Task ID (unique identifier). `Arc<str>` so reactor bookkeeping can
    /// share refcounts instead of deep-cloning on every schedule event.
    task_id: Arc<str>,

    /// Distro responsibility key (`ip:port`), matching upstream
    /// `IpPortBasedClient.getResponsibleTagFromId()`.
    responsible_id: Arc<str>,

    /// Normalized check interval (adaptive)
    check_rt_normalized: Duration,

    /// Best check time observed
    check_rt_best: Duration,

    /// Worst check time observed
    check_rt_worst: Duration,

    /// Last check time
    check_rt_last: Duration,

    /// Second to last check time
    check_rt_last_last: Duration,

    /// Task start time
    start_time: i64,

    /// Consecutive failure count
    consecutive_failures: u32,

    /// Consecutive success count (needed for recovery from unhealthy)
    consecutive_successes: u32,

    /// Current health status
    healthy: bool,

    /// Check type
    check_type: HealthCheckType,
}

impl std::fmt::Debug for HealthCheckTask {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HealthCheckTask")
            .field("task_id", &self.task_id)
            .field("instance", &self.instance)
            .field("healthy", &self.healthy)
            .field("consecutive_failures", &self.consecutive_failures)
            .field("check_type", &self.check_type)
            .finish()
    }
}

impl HealthCheckTask {
    /// Create a new health check task
    pub fn new(
        instance: Instance,
        namespace: String,
        group_name: String,
        service_name: String,
        cluster_config: ClusterConfig,
        config: Arc<HealthCheckConfig>,
        naming_service: Arc<NamingService>,
        raft_node: Option<Arc<RaftNode>>,
    ) -> Self {
        // Upstream `HealthCheckTaskV2` checks every published service of an
        // `ip:port` client with that service's own ClusterMetadata. Including
        // the service identity avoids collisions when several services share
        // an instance address, while `responsible_id` stays `ip:port`.
        let task_id: Arc<str> = Arc::from(format!(
            "{namespace}:{group_name}:{service_name}:{}:{}:{}",
            instance.ip, instance.port, instance.cluster_name
        ));
        let responsible_id: Arc<str> = Arc::from(format!("{}:{}", instance.ip, instance.port));
        let check_type = HealthCheckType::from_str(&cluster_config.health_check_type);

        let check_rt_normalized = Self::init_check_interval(&config, &check_type);
        let healthy = instance.healthy;

        Self {
            instance,
            namespace,
            group_name,
            service_name,
            cluster_config,
            config,
            naming_service,
            raft_node,
            task_id,
            responsible_id,
            check_rt_normalized,
            check_rt_best: Duration::from_secs(9999),
            check_rt_worst: Duration::ZERO,
            check_rt_last: Duration::ZERO,
            check_rt_last_last: Duration::ZERO,
            start_time: batata_common::datetime::Utc::now().timestamp_millis(),
            consecutive_failures: 0,
            consecutive_successes: 0,
            healthy,
            check_type,
        }
    }

    /// Initialize the first check delay with upstream's nested random draw.
    ///
    /// `HealthCheckTaskV2.initCheckRt()` (production, `switchDomain != null`)
    /// computes `LOWER_CHECK_RT + RandomUtils.nextInt(0,
    /// RandomUtils.nextInt(0, switchDomain.getTcpHealthParams().getMax()))`:
    /// mean ~3250ms with default max 5000, vs 4500ms for a single uniform draw.
    /// This initial delay governs how long a fresh task takes to warm up to the
    /// HTTP min interval (500ms) and therefore fresh-task detection latency.
    fn init_check_interval(config: &HealthCheckConfig, check_type: &HealthCheckType) -> Duration {
        match check_type {
            HealthCheckType::Tcp | HealthCheckType::Http => {
                let max = config.tcp_health_params.max.max(1);
                let outer = rand::random_range(0..max);
                // Upstream `RandomUtils.nextInt(0, 0)` throws and `doHealthCheck`
                // retries on the next tick; short-circuit that ~1/max edge case.
                let random_delay = if outer > 0 {
                    rand::random_range(0..outer)
                } else {
                    0
                };
                Duration::from_millis(LOWER_CHECK_RT + random_delay)
            }
            HealthCheckType::None
            | HealthCheckType::Ttl
            | HealthCheckType::Grpc
            | HealthCheckType::Mysql
            | HealthCheckType::Script
            | HealthCheckType::Docker => Duration::from_secs(5),
        }
    }

    /// Get task ID
    pub fn get_task_id(&self) -> &str {
        &self.task_id
    }

    /// Get the Distro responsibility key (`ip:port`).
    pub fn responsible_id(&self) -> &str {
        &self.responsible_id
    }

    /// Refresh cluster metadata before each probe.
    ///
    /// Upstream `HealthCheckTaskV2.doHealthCheck()` reads
    /// `NamingMetadataManager.getServiceMetadata(...)` on every tick, so
    /// changing a cluster's health checker (TCP ↔ HTTP, custom path, check
    /// port) takes effect without restarting the instance or task.
    pub fn refresh_cluster_config(&mut self) {
        if let Some(cfg) = self.naming_service.get_cluster_config(
            &self.namespace,
            &self.group_name,
            &self.service_name,
            &self.cluster_config.name,
        ) {
            let new_type = HealthCheckType::from_str(&cfg.health_check_type);
            if new_type != self.check_type {
                // Upstream keeps `checkRtNormalized` across checker type edits;
                // `reEvaluateCheckRt` adapts from the current value.
                let (_, min_ms, max_ms) = self.check_params_for(&new_type);
                self.check_rt_normalized = Duration::from_millis(
                    (self.check_rt_normalized.as_millis() as u64).clamp(min_ms, max_ms),
                );
                self.check_type = new_type;
            }
            self.cluster_config = cfg;
        }
    }

    /// Get normalized check interval (adaptive)
    pub fn get_check_rt_normalized(&self) -> Duration {
        self.check_rt_normalized
    }

    /// Execute the health check
    pub async fn do_check<P>(&mut self, processor: &P) -> HealthCheckResult
    where
        P: HealthCheckProcessor,
    {
        let start_time = std::time::Instant::now();

        // Perform health check
        let result = processor.check(&self.instance, &self.cluster_config).await;

        let response_time = start_time.elapsed();

        // Update check time statistics
        self.update_check_time_stats(response_time);

        // Process result
        self.process_result(result.clone(), response_time).await;

        result
    }

    /// Update check time statistics (matches Nacos logic)
    fn update_check_time_stats(&mut self, response_time: Duration) {
        self.check_rt_last_last = self.check_rt_last;
        self.check_rt_last = response_time;

        if response_time < self.check_rt_best {
            self.check_rt_best = response_time;
        }

        if response_time > self.check_rt_worst {
            self.check_rt_worst = response_time;
        }
    }

    /// Process health check result and update status.
    ///
    /// Mirrors Nacos `HealthCheckCommonV2.checkOk` / `checkFail` /
    /// `checkFailNow` and `reEvaluateCheckRt`: consecutive failures >=
    /// `checkTimes` flip healthy -> unhealthy, consecutive successes >=
    /// `checkTimes` flip unhealthy -> healthy, and the check interval is an
    /// EMA over the sampled response time clamped to `[min, max]`.
    async fn process_result(&mut self, result: HealthCheckResult, response_time: Duration) {
        let threshold = self.config.get_failure_threshold();

        if result.success {
            self.consecutive_failures = 0;
            self.consecutive_successes += 1;

            if !self.healthy && self.consecutive_successes >= threshold {
                self.healthy = true;
                info!(
                    "Instance {}:{} became healthy after {} consecutive successes",
                    self.instance.ip, self.instance.port, self.consecutive_successes
                );
                self.update_naming_service_health(true).await;
            }

            // Upstream `HealthCheckCommonV2.reEvaluateCheckRt(rt, ...)` on 200 / TCP connect OK.
            self.re_evaluate_check_rt(response_time.as_millis() as f64);
        } else {
            self.consecutive_successes = 0;
            self.consecutive_failures += 1;

            if self.healthy && (result.immediate_fail || self.consecutive_failures >= threshold) {
                self.healthy = false;
                warn!(
                    "Instance {}:{} became unhealthy after {} consecutive failures: {:?}",
                    self.instance.ip, self.instance.port, self.consecutive_failures, result.message
                );
                self.update_naming_service_health(false).await;
            } else if self.consecutive_failures < threshold {
                debug!(
                    "Instance {}:{} health check failed ({}/{}): {:?}",
                    self.instance.ip,
                    self.instance.port,
                    self.consecutive_failures,
                    threshold,
                    result.message
                );
            }

            // Upstream samples `params.max` for `checkFailNow` (ConnectException /
            // unexpected HTTP status) and `normalized * 2` for soft `checkFail`
            // (timeout / HTTP 503 or 302).
            let max_ms = self.check_params().2 as f64;
            let sample_ms = if result.immediate_fail {
                max_ms
            } else {
                self.check_rt_normalized.as_millis() as f64 * 2.0
            };
            self.re_evaluate_check_rt(sample_ms);
        }
    }

    /// `(factor, min_ms, max_ms)` for the active check type.
    fn check_params(&self) -> (f64, u64, u64) {
        self.check_params_for(&self.check_type)
    }

    fn check_params_for(&self, check_type: &HealthCheckType) -> (f64, u64, u64) {
        match check_type {
            HealthCheckType::Tcp => (
                self.config.get_tcp_factor(),
                self.config.tcp_health_params.min,
                self.config.tcp_health_params.max,
            ),
            HealthCheckType::Http => (
                self.config.get_http_factor(),
                self.config.http_health_params.min,
                self.config.http_health_params.max,
            ),
            HealthCheckType::None
            | HealthCheckType::Ttl
            | HealthCheckType::Grpc
            | HealthCheckType::Mysql
            | HealthCheckType::Script
            | HealthCheckType::Docker => (0.75, 2000, 5000),
        }
    }

    /// Upstream `HealthCheckCommonV2.reEvaluateCheckRt`:
    /// `normalized = clamp(factor * normalized + (1 - factor) * sample, min, max)`.
    fn re_evaluate_check_rt(&mut self, sample_ms: f64) {
        let (factor, min_ms, max_ms) = self.check_params();
        let current = self.check_rt_normalized.as_millis() as f64;
        let next = factor * current + (1.0 - factor) * sample_ms;
        self.check_rt_normalized =
            Duration::from_millis((next.round() as u64).clamp(min_ms, max_ms));
    }

    /// Update health status through the authoritative channel.
    ///
    /// For persistent instances this is `RaftRequest::PersistentInstanceUpdate`,
    /// the batata counterpart of upstream `PersistentHealthStatusSynchronizer`
    /// -> `PersistentClientOperationServiceImpl.updateInstance`. Every node's
    /// in-memory view is updated by `NamingApplyHookImpl` on Raft apply, so no
    /// node can keep a divergent local health state.
    ///
    /// When no Raft node exists (dev mode) or for ephemeral instances, fall
    /// back to the local `NamingService` health update.
    async fn update_naming_service_health(&self, healthy: bool) {
        if !self.instance.ephemeral
            && let Some(ref raft) = self.raft_node
        {
            let cluster_name = if self.instance.cluster_name.is_empty() {
                "DEFAULT"
            } else {
                &self.instance.cluster_name
            };
            let req =
                RaftRequest::PersistentInstanceUpdate(Box::new(PersistentInstanceUpdatePayload {
                    namespace_id: self.namespace.clone(),
                    group_name: self.group_name.clone(),
                    service_name: self.service_name.clone(),
                    instance_id: build_instance_key_parts(
                        &self.instance.ip,
                        self.instance.port,
                        cluster_name,
                    ),
                    ip: None,
                    port: None,
                    weight: None,
                    healthy: Some(healthy),
                    enabled: None,
                    metadata: None,
                    now_ms: batata_common::datetime::Utc::now().timestamp_millis(),
                }));
            let write_started = std::time::Instant::now();
            let outcome = raft.write(req).await;
            let write_elapsed = write_started.elapsed();
            match outcome {
                Ok(resp) if resp.success => {
                    if write_elapsed.as_millis() >= 1000 {
                        warn!(
                            elapsed_ms = write_elapsed.as_millis(),
                            "Slow Raft health update commit for {}:{} -> {}",
                            self.instance.ip,
                            self.instance.port,
                            healthy
                        );
                    }
                    debug!(
                        elapsed_ms = write_elapsed.as_millis(),
                        "Updated persistent instance {}:{} health to {} via Raft",
                        self.instance.ip,
                        self.instance.port,
                        healthy
                    );
                }
                Ok(resp) => {
                    warn!(
                        "Raft rejected health update for {}:{} ({}): {}",
                        self.instance.ip,
                        self.instance.port,
                        healthy,
                        resp.message.unwrap_or_default()
                    );
                }
                Err(e) => {
                    warn!(
                        "Raft write failed for health update {}:{} ({}): {}",
                        self.instance.ip, self.instance.port, healthy, e
                    );
                }
            }
            return;
        }

        if self.naming_service.update_instance_health(
            &self.namespace,
            &self.group_name,
            &self.service_name,
            &self.instance.ip,
            self.instance.port,
            &self.instance.cluster_name,
            healthy,
        ) {
            debug!(
                "Updated instance {}:{} health status to {} in naming service",
                self.instance.ip, self.instance.port, healthy
            );
        } else {
            warn!(
                "Failed to update instance {}:{} health status to {} in naming service",
                self.instance.ip, self.instance.port, healthy
            );
        }
    }

    /// Get current health status
    pub fn is_healthy(&self) -> bool {
        self.healthy
    }

    /// Get consecutive failure count
    pub fn get_consecutive_failures(&self) -> u32 {
        self.consecutive_failures
    }

    /// Get task start time
    pub fn get_start_time(&self) -> i64 {
        self.start_time
    }

    /// Get check type
    pub fn get_check_type(&self) -> &HealthCheckType {
        &self.check_type
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Upstream `HealthCheckTaskV2.initCheckRt()` nested random first delay
    /// (mean ~3250ms), not a single uniform draw over [0, 5000] (mean 4500ms).
    #[test]
    fn test_initial_check_interval_matches_upstream_nested_random() {
        let config = HealthCheckConfig::default();
        let samples = 2000;
        let mut sum = 0u64;
        let max_bound = LOWER_CHECK_RT + config.tcp_health_params.max;
        for _ in 0..samples {
            let interval = HealthCheckTask::init_check_interval(&config, &HealthCheckType::Http);
            let ms = interval.as_millis() as u64;
            assert!(ms >= LOWER_CHECK_RT && ms < max_bound);
            sum += ms;
        }
        let mean = sum / samples;
        assert!(
            (2900..=3600).contains(&mean),
            "unexpected initial interval mean {mean}ms (upstream nested random ~3250ms)"
        );
    }

    #[test]
    fn test_task_id_format() {
        let instance = Instance {
            ip: "127.0.0.1".to_string(),
            port: 8080,
            cluster_name: "DEFAULT".to_string(),
            ..Default::default()
        };
        let config = Arc::new(HealthCheckConfig::default());
        let cluster_config = ClusterConfig::default();
        let naming_service = Arc::new(NamingService::default());

        let task = HealthCheckTask::new(
            instance.clone(),
            "public".to_string(),
            "DEFAULT_GROUP".to_string(),
            "test-service".to_string(),
            cluster_config,
            config,
            naming_service,
            None,
        );

        assert_eq!(
            task.get_task_id(),
            "public:DEFAULT_GROUP:test-service:127.0.0.1:8080:DEFAULT"
        );
        assert_eq!(task.responsible_id(), "127.0.0.1:8080");
    }

    #[test]
    fn test_task_initial_state() {
        let instance = Instance {
            healthy: true,
            ..Default::default()
        };
        let config = Arc::new(HealthCheckConfig::default());
        let cluster_config = ClusterConfig::default();
        let naming_service = Arc::new(NamingService::default());

        let task = HealthCheckTask::new(
            instance,
            "public".to_string(),
            "DEFAULT_GROUP".to_string(),
            "test-service".to_string(),
            cluster_config,
            config,
            naming_service,
            None,
        );

        assert!(task.is_healthy());
        assert_eq!(task.get_consecutive_failures(), 0);
        assert!(task.get_start_time() > 0);
    }

    struct AlwaysResult {
        success: bool,
        immediate_fail: bool,
    }

    impl HealthCheckProcessor for AlwaysResult {
        async fn check(
            &self,
            _instance: &Instance,
            _cluster_config: &ClusterConfig,
        ) -> HealthCheckResult {
            if self.success {
                HealthCheckResult::ok(1)
            } else if self.immediate_fail {
                HealthCheckResult::fail_now("test hard failure", 1)
            } else {
                HealthCheckResult::fail("test failure", 1)
            }
        }

        fn get_type(&self) -> HealthCheckType {
            HealthCheckType::None
        }
    }

    /// Upstream `SwitchDomain.checkTimes=3`: health flips only after 3
    /// consecutive failures/successes, and only state transitions emit writes.
    #[tokio::test]
    async fn test_check_times_transitions_and_recovery() {
        let naming_service = Arc::new(NamingService::new());
        let instance = Instance {
            ip: "10.1.2.3".to_string(),
            port: 8080,
            cluster_name: "DEFAULT".to_string(),
            healthy: true,
            enabled: true,
            ephemeral: false,
            ..Default::default()
        };
        naming_service.register_instance("public", "DEFAULT_GROUP", "svc", instance.clone());

        let mut task = HealthCheckTask::new(
            instance,
            "public".to_string(),
            "DEFAULT_GROUP".to_string(),
            "svc".to_string(),
            ClusterConfig::default(),
            Arc::new(HealthCheckConfig {
                check_times: 3,
                health_check_enabled: false,
                ..Default::default()
            }),
            naming_service.clone(),
            None,
        );

        let fail = AlwaysResult {
            success: false,
            immediate_fail: false,
        };
        let ok = AlwaysResult {
            success: true,
            immediate_fail: false,
        };

        for i in 1..=2 {
            task.do_check(&fail).await;
            assert!(task.is_healthy(), "must stay healthy after {} failures", i);
            assert!(
                naming_service.get_instances("public", "DEFAULT_GROUP", "svc", "", false)[0]
                    .healthy
            );
        }
        task.do_check(&fail).await;
        assert!(!task.is_healthy());
        assert!(
            !naming_service.get_instances("public", "DEFAULT_GROUP", "svc", "", false)[0].healthy
        );

        for i in 1..=2 {
            task.do_check(&ok).await;
            assert!(
                !task.is_healthy(),
                "must stay unhealthy after {} successes",
                i
            );
        }
        task.do_check(&ok).await;
        assert!(task.is_healthy());
        assert!(
            naming_service.get_instances("public", "DEFAULT_GROUP", "svc", "", false)[0].healthy
        );

        // Upstream `checkFailNow`: a hard failure flips healthy on the first
        // probe without waiting for `checkTimes`.
        let fail_now = AlwaysResult {
            success: false,
            immediate_fail: true,
        };
        task.do_check(&fail_now).await;
        assert!(!task.is_healthy());
        assert!(
            !naming_service.get_instances("public", "DEFAULT_GROUP", "svc", "", false)[0].healthy
        );
    }

    /// Upstream keeps `checkRtNormalized` when a cluster's checker type is
    /// edited (TCP -> HTTP), rather than re-sampling the initial random delay.
    #[test]
    fn test_checker_type_change_preserves_adaptive_interval() {
        let naming = Arc::new(NamingService::new());
        let instance = Instance {
            ip: "10.0.0.1".to_string(),
            port: 8080,
            cluster_name: "DEFAULT".to_string(),
            healthy: true,
            enabled: true,
            ephemeral: false,
            ..Default::default()
        };
        naming.register_instance("public", "DEFAULT_GROUP", "svc", instance.clone());
        let mut task = HealthCheckTask::new(
            instance,
            "public".to_string(),
            "DEFAULT_GROUP".to_string(),
            "svc".to_string(),
            ClusterConfig {
                name: "DEFAULT".to_string(),
                health_check_type: "TCP".to_string(),
                ..Default::default()
            },
            Arc::new(HealthCheckConfig::default()),
            naming.clone(),
            None,
        );
        task.check_rt_normalized = Duration::from_millis(1200);
        naming.update_cluster_health_check(
            "public",
            "DEFAULT_GROUP",
            "svc",
            "DEFAULT",
            "HTTP",
            80,
            true,
        );

        task.refresh_cluster_config();
        assert_eq!(task.get_check_type(), &HealthCheckType::Http);
        assert_eq!(task.get_check_rt_normalized(), Duration::from_millis(1200));
    }

    /// Upstream `HealthCheckCommonV2.reEvaluateCheckRt`: EMA of the sampled
    /// response time clamped to `[min, max]` (HTTP factor 0.85, 500..5000ms).
    #[test]
    fn test_adaptive_interval_matches_upstream_ema() {
        let cluster = ClusterConfig {
            name: "DEFAULT".to_string(),
            health_check_type: "HTTP".to_string(),
            ..Default::default()
        };
        let mut task = HealthCheckTask::new(
            Instance::default(),
            "public".to_string(),
            "DEFAULT_GROUP".to_string(),
            "svc".to_string(),
            cluster,
            Arc::new(HealthCheckConfig::default()),
            Arc::new(NamingService::default()),
            None,
        );

        task.check_rt_normalized = Duration::from_millis(2000);
        // Fast HTTP success: 0.85 * 2000 + 0.15 * 1 = 1700.15 -> 1700ms.
        task.re_evaluate_check_rt(1.0);
        assert_eq!(task.get_check_rt_normalized(), Duration::from_millis(1700));
        // Immediate failure sample = max (5000ms): 0.85 * 1700 + 0.15 * 5000 = 2195ms.
        task.re_evaluate_check_rt(5000.0);
        assert_eq!(task.get_check_rt_normalized(), Duration::from_millis(2195));
        // Repeated fast successes converge to min (500ms).
        for _ in 0..30 {
            task.re_evaluate_check_rt(1.0);
        }
        assert_eq!(task.get_check_rt_normalized(), Duration::from_millis(500));
    }
}
