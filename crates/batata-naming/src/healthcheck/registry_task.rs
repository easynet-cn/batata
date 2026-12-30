//! Registry-driven health check task
//!
//! A check task that reads its configuration from InstanceCheckRegistry,
//! executes the appropriate check protocol, and updates the registry result.

use std::sync::Arc;
use std::time::Duration;

use sea_orm::{ConnectionTrait, Database, DbBackend, Statement};
use tracing::{debug, warn};

use super::registry::{CheckStatus, CheckType, InstanceCheckRegistry};

/// A check task driven by InstanceCheckRegistry
pub struct RegistryCheckTask {
    check_key: String,
    registry: Arc<InstanceCheckRegistry>,
}

impl RegistryCheckTask {
    /// Create a new registry check task
    pub fn new(check_key: String, registry: Arc<InstanceCheckRegistry>) -> Self {
        Self {
            check_key,
            registry,
        }
    }

    /// Execute one check cycle:
    /// 1. Read config from registry
    /// 2. Execute TCP/HTTP/gRPC check (skip TTL/None)
    /// 3. Call registry.update_check_result() (handles thresholds + sync)
    pub async fn execute(&self) {
        let config = match self.registry.get_check_config(&self.check_key) {
            Some(c) => c,
            None => {
                debug!("Check {} no longer in registry, skipping", self.check_key);
                return;
            }
        };

        // Only execute active checks
        if !config.check_type.is_active() {
            return;
        }

        let start = std::time::Instant::now();

        let default_tcp_addr = format!("{}:{}", config.ip, config.port);
        let default_http_url = format!("http://{}:{}/health", config.ip, config.port);

        let (success, output) = match config.check_type {
            CheckType::Tcp => {
                let addr = config.tcp_addr.as_deref().unwrap_or(&default_tcp_addr);
                execute_tcp_check(addr, config.timeout).await
            }
            CheckType::Http => {
                let url = config.http_url.as_deref().unwrap_or(&default_http_url);
                let (status, output) =
                    execute_http_check(url, config.timeout, config.tls_skip_verify).await;
                let response_time_ms = start.elapsed().as_millis() as u64;
                self.registry
                    .update_check_result_with_status(
                        &self.check_key,
                        status,
                        output,
                        response_time_ms,
                    )
                    .await;
                return;
            }
            CheckType::Grpc => {
                let addr = config.grpc_addr.as_deref().unwrap_or(&default_tcp_addr);
                execute_grpc_check(addr, config.timeout).await
            }
            CheckType::Mysql => {
                if let Some(ref db_url) = config.db_url {
                    execute_db_check(db_url, config.timeout).await
                } else {
                    // Fallback: TCP connection check on the default address
                    let addr = config.tcp_addr.as_deref().unwrap_or(&default_tcp_addr);
                    execute_tcp_check(addr, config.timeout).await
                }
            }
            CheckType::Script => {
                let (status, out) = execute_script_check(
                    config.script.as_deref(),
                    config.args.as_deref(),
                    config.timeout,
                )
                .await;
                let response_time_ms = start.elapsed().as_millis() as u64;
                self.registry
                    .update_check_result_with_status(&self.check_key, status, out, response_time_ms)
                    .await;
                return;
            }
            CheckType::Docker => {
                let (status, out) = execute_docker_check(
                    config.docker_container_id.as_deref(),
                    config.script.as_deref(),
                    config.args.as_deref(),
                    config.timeout,
                )
                .await;
                let response_time_ms = start.elapsed().as_millis() as u64;
                self.registry
                    .update_check_result_with_status(&self.check_key, status, out, response_time_ms)
                    .await;
                return;
            }
            CheckType::None | CheckType::Ttl => return,
        };

        let response_time_ms = start.elapsed().as_millis() as u64;

        self.registry
            .update_check_result(&self.check_key, success, output, response_time_ms)
            .await;
    }

    /// Get the check interval, or None if the check was removed from registry
    pub fn interval(&self) -> Option<Duration> {
        self.registry
            .get_check_config(&self.check_key)
            .map(|c| c.interval)
    }

    /// Get the check key
    pub fn check_key(&self) -> &str {
        &self.check_key
    }

    /// Responsibility id for cluster gating. Uses the check's `ip:port` so
    /// the same backend is always probed from the same node (matches how
    /// `DistroMapper` hashes instance keys in the naming plane). Falls back
    /// to the check_key itself when the config has been removed.
    pub fn responsible_id(&self) -> String {
        match self.registry.get_check_config(&self.check_key) {
            Some(cfg) => format!("{}:{}", cfg.ip, cfg.port),
            None => self.check_key.clone(),
        }
    }
}

/// Execute a TCP health check
async fn execute_tcp_check(addr: &str, timeout_duration: Duration) -> (bool, String) {
    match tokio::time::timeout(timeout_duration, tokio::net::TcpStream::connect(addr)).await {
        Ok(Ok(_stream)) => {
            debug!("TCP check passed: {}", addr);
            (true, format!("TCP check passed: {}", addr))
        }
        Ok(Err(e)) => {
            debug!("TCP check failed: {} - {}", addr, e);
            (false, format!("TCP check failed: {} - {}", addr, e))
        }
        Err(_) => {
            debug!("TCP check timeout: {}", addr);
            (false, format!("TCP check timeout: {}", addr))
        }
    }
}

/// Shared reqwest clients for HTTP health checks.
///
/// Upstream Consul expects a valid TLS certificate by default
/// (`TLSSkipVerify` defaults to `false`); only checks explicitly opting into
/// `tls_skip_verify` disable verification. Reusing clients avoids rebuilding
/// TLS connectors on every probe, but idle HTTP connections must **not** be
/// pooled: `CheckHTTP.Start()` in `consul/agent/checks/check.go:388-390` sets
/// `trans.DisableKeepAlives = true` ("to prevent failing checks due to the
/// keepalive interval"), so every probe opens a fresh TCP connection. With a
/// pooled keep-alive connection, closing the probe listener (N5 `down`) can
/// keep passing checks indefinitely on the stale connection instead of
/// flipping them critical like upstream.
fn http_check_client(tls_skip_verify: bool) -> &'static reqwest::Client {
    static VERIFIED: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    static INSECURE: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    let slot = if tls_skip_verify {
        &INSECURE
    } else {
        &VERIFIED
    };
    slot.get_or_init(|| {
        let mut builder = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .pool_max_idle_per_host(0);
        if tls_skip_verify {
            builder = builder.danger_accept_invalid_certs(true);
        }
        builder
            .build()
            .expect("valid HTTP health check client config")
    })
}

/// Upstream Consul HTTP check classification
/// (`consul/agent/checks/check.go:505-517`): 2xx = Passing, 429 = Warning,
/// everything else (including 3xx) = Critical.
fn http_status_to_check_status(code: u16) -> CheckStatus {
    if (200..=299).contains(&code) {
        CheckStatus::Passing
    } else if code == 429 {
        CheckStatus::Warning
    } else {
        CheckStatus::Critical
    }
}

/// Execute an HTTP health check
async fn execute_http_check(
    url: &str,
    timeout_duration: Duration,
    tls_skip_verify: bool,
) -> (CheckStatus, String) {
    // Use reqwest for proper HTTP/HTTPS support, redirects, and connection handling.
    // Consul interprets status codes: 2xx = passing, 429 = warning, else = critical.
    let client = http_check_client(tls_skip_verify);

    match client.get(url).timeout(timeout_duration).send().await {
        Ok(response) => {
            let code = response.status().as_u16();
            (
                http_status_to_check_status(code),
                format!("HTTP {} {}: status {}", "GET", url, code),
            )
        }
        Err(e) => {
            let output = if e.is_timeout() {
                format!("HTTP check timeout: {}", url)
            } else if e.is_connect() {
                format!("HTTP connection failed: {} - {}", url, e)
            } else {
                format!("HTTP check failed: {} - {}", url, e)
            };
            (CheckStatus::Critical, output)
        }
    }
}

/// Execute a gRPC health check.
///
/// Connects to the gRPC endpoint and verifies the server responds with HTTP/2.
/// The address format is `host:port[/service]`.
///
/// Uses a TCP connection + HTTP/2 connection preface to validate the gRPC server
/// is alive and accepting connections.
async fn execute_grpc_check(addr: &str, timeout_duration: Duration) -> (bool, String) {
    // Parse address: strip optional "/service" suffix (Consul format: "host:port/service")
    let (endpoint, service_name) = match addr.find('/') {
        Some(idx) => (&addr[..idx], &addr[idx + 1..]),
        None => (addr, ""),
    };

    let endpoint_url = format!("http://{}", endpoint);
    match tokio::time::timeout(timeout_duration, async {
        let channel = tonic::transport::Endpoint::from_shared(endpoint_url)
            .map_err(|e| format!("Invalid endpoint: {}", e))?
            .connect_timeout(timeout_duration)
            .connect()
            .await
            .map_err(|e| format!("Connection failed: {}", e))?;

        // Call grpc.health.v1.Health/Check using tonic raw codec
        let mut client = tonic::client::Grpc::new(channel);
        client
            .ready()
            .await
            .map_err(|e| format!("Service not ready: {}", e))?;

        let path = http::uri::PathAndQuery::from_static("/grpc.health.v1.Health/Check");
        let codec =
            tonic_prost::ProstCodec::<GrpcHealthCheckRequest, GrpcHealthCheckResponse>::default();

        let request = tonic::Request::new(GrpcHealthCheckRequest {
            service: service_name.to_string(),
        });

        let response = client
            .unary(request, path, codec)
            .await
            .map_err(|e| format!("Health check RPC failed: {}", e))?;

        let status = response.into_inner().status;
        // ServingStatus: UNKNOWN=0, SERVING=1, NOT_SERVING=2, SERVICE_UNKNOWN=3
        if status == 1 {
            Ok(())
        } else {
            let status_name = match status {
                0 => "UNKNOWN",
                2 => "NOT_SERVING",
                3 => "SERVICE_UNKNOWN",
                _ => "INVALID",
            };
            Err(format!("gRPC {} serving status: {}", addr, status_name))
        }
    })
    .await
    {
        Ok(Ok(())) => {
            debug!("gRPC health check passed: {}", addr);
            (true, format!("gRPC health check passed: {}", addr))
        }
        Ok(Err(e)) => {
            debug!("gRPC health check failed: {} - {}", addr, e);
            (false, format!("gRPC health check failed: {} - {}", addr, e))
        }
        Err(_) => {
            debug!("gRPC health check timeout: {}", addr);
            (false, format!("gRPC health check timeout: {}", addr))
        }
    }
}

/// gRPC Health Check Request (grpc.health.v1.HealthCheckRequest)
#[derive(Clone, PartialEq, prost::Message)]
struct GrpcHealthCheckRequest {
    #[prost(string, tag = "1")]
    service: String,
}

/// gRPC Health Check Response (grpc.health.v1.HealthCheckResponse)
#[derive(Clone, PartialEq, prost::Message)]
struct GrpcHealthCheckResponse {
    /// ServingStatus: UNKNOWN=0, SERVING=1, NOT_SERVING=2, SERVICE_UNKNOWN=3
    #[prost(int32, tag = "1")]
    status: i32,
}

/// Execute a database health check via sea-orm.
///
/// Connects to the database using the provided URL and executes a simple
/// query (`SELECT 1`) to verify connectivity. Supports MySQL, PostgreSQL,
/// and SQLite via sea-orm's backend detection.
async fn execute_db_check(db_url: &str, timeout_duration: Duration) -> (bool, String) {
    match tokio::time::timeout(timeout_duration, async {
        // sea-orm auto-detects backend from URL prefix (mysql://, postgres://, sqlite://)
        let db = Database::connect(db_url)
            .await
            .map_err(|e| format!("Database connection failed: {}", e))?;

        // Determine the SQL dialect for a simple health query
        let sql = match db.get_database_backend() {
            DbBackend::MySql | DbBackend::Postgres => "SELECT 1",
            DbBackend::Sqlite => "SELECT 1",
            _ => "SELECT 1",
        };

        db.execute_raw(Statement::from_string(db.get_database_backend(), sql))
            .await
            .map_err(|e| format!("Database query failed: {}", e))?;

        // Close connection
        db.close().await.ok();
        Ok::<_, String>(())
    })
    .await
    {
        Ok(Ok(())) => {
            debug!("Database check passed: {}", db_url);
            (
                true,
                format!("Database check passed: {}", sanitize_db_url(db_url)),
            )
        }
        Ok(Err(e)) => {
            warn!("Database check failed: {} - {}", sanitize_db_url(db_url), e);
            (
                false,
                format!("Database check failed: {} - {}", sanitize_db_url(db_url), e),
            )
        }
        Err(_) => {
            warn!("Database check timeout: {}", sanitize_db_url(db_url));
            (
                false,
                format!("Database check timeout: {}", sanitize_db_url(db_url)),
            )
        }
    }
}

/// Sanitize database URL for logging (hide password)
fn sanitize_db_url(url: &str) -> String {
    if let Some(at_pos) = url.find('@')
        && let Some(colon_pos) = url[..at_pos].rfind(':')
    {
        let prefix = &url[..colon_pos + 1];
        let suffix = &url[at_pos..];
        return format!("{}***{}", prefix, suffix);
    }
    url.to_string()
}

/// Execute a Consul-compatible script health check.
///
/// Exit code mapping (matches Consul's check_monitor.go):
/// - 0 → Passing
/// - 1 → Warning
/// - any other → Critical
///
/// If both `script` and `args` are provided, `args` takes precedence
/// (args[0] is the program, args[1..] are arguments).
/// If only `script` is provided, it is executed via shell (`sh -c`).
async fn execute_script_check(
    script: Option<&str>,
    args: Option<&[String]>,
    timeout_duration: Duration,
) -> (CheckStatus, String) {
    let start = std::time::Instant::now();

    // Determine the command to execute
    let program: &str;
    let cmd_args: Vec<String>;

    if let Some(arg_list) = args {
        if arg_list.is_empty() {
            return (
                CheckStatus::Critical,
                "Script check: args array is empty".to_string(),
            );
        }
        program = &arg_list[0];
        cmd_args = arg_list[1..].to_vec();
    } else if let Some(s) = script {
        // Execute via shell to support pipes, redirects, etc.
        program = "sh";
        cmd_args = vec!["-c".to_string(), s.to_string()];
    } else {
        return (
            CheckStatus::Critical,
            "Script check: neither script nor args provided".to_string(),
        );
    }

    let result = tokio::time::timeout(timeout_duration, async {
        tokio::process::Command::new(program)
            .kill_on_drop(true)
            .args(&cmd_args)
            .output()
            .await
    })
    .await;

    match result {
        Ok(Ok(output)) => {
            let stdout = String::from_utf8_lossy(&output.stdout).to_string();
            let stderr = String::from_utf8_lossy(&output.stderr).to_string();
            let combined = if stderr.is_empty() {
                stdout
            } else if stdout.is_empty() {
                stderr
            } else {
                format!("{}\n{}", stdout, stderr)
            };

            let status = match output.status.code() {
                Some(0) => CheckStatus::Passing,
                Some(1) => CheckStatus::Warning,
                Some(_) | None => CheckStatus::Critical,
            };

            debug!(
                "Script check exited with status {:?} ({}ms)",
                status,
                start.elapsed().as_millis()
            );
            (status, combined)
        }
        Ok(Err(e)) => {
            warn!("Script check execution failed: {}", e);
            (
                CheckStatus::Critical,
                format!("Script execution failed: {}", e),
            )
        }
        Err(_) => {
            warn!("Script check timed out after {:?}", timeout_duration);
            (
                CheckStatus::Critical,
                format!("Script check timed out after {:?}", timeout_duration),
            )
        }
    }
}

/// Execute a Consul-compatible Docker health check.
///
/// Runs the command inside the specified Docker container via `docker exec`.
/// Exit code mapping is the same as script checks.
/// Requires the `docker` CLI to be available on the host.
async fn execute_docker_check(
    container_id: Option<&str>,
    script: Option<&str>,
    args: Option<&[String]>,
    timeout_duration: Duration,
) -> (CheckStatus, String) {
    let Some(container) = container_id else {
        return (
            CheckStatus::Critical,
            "Docker check: no container ID specified".to_string(),
        );
    };

    let start = std::time::Instant::now();

    // Build the docker exec command: docker exec <container> <program> [args...]
    let mut docker_args = vec!["exec".to_string(), container.to_string()];

    if let Some(arg_list) = args {
        if arg_list.is_empty() {
            return (
                CheckStatus::Critical,
                "Docker check: args array is empty".to_string(),
            );
        }
        docker_args.extend(arg_list.iter().cloned());
    } else if let Some(s) = script {
        docker_args.push("sh".to_string());
        docker_args.push("-c".to_string());
        docker_args.push(s.to_string());
    } else {
        return (
            CheckStatus::Critical,
            "Docker check: neither script nor args provided".to_string(),
        );
    }

    let result = tokio::time::timeout(timeout_duration, async {
        tokio::process::Command::new("docker")
            .kill_on_drop(true)
            .args(&docker_args)
            .output()
            .await
    })
    .await;

    match result {
        Ok(Ok(output)) => {
            let stdout = String::from_utf8_lossy(&output.stdout).to_string();
            let stderr = String::from_utf8_lossy(&output.stderr).to_string();
            let combined = if stderr.is_empty() {
                stdout
            } else if stdout.is_empty() {
                stderr
            } else {
                format!("{}\n{}", stdout, stderr)
            };

            let status = match output.status.code() {
                Some(0) => CheckStatus::Passing,
                Some(1) => CheckStatus::Warning,
                Some(_) | None => CheckStatus::Critical,
            };

            debug!(
                "Docker check exited with status {:?} ({}ms)",
                status,
                start.elapsed().as_millis()
            );
            (status, combined)
        }
        Ok(Err(e)) => {
            warn!("Docker check execution failed: {}", e);
            (CheckStatus::Critical, format!("Docker exec failed: {}", e))
        }
        Err(_) => {
            warn!("Docker check timed out after {:?}", timeout_duration);
            (
                CheckStatus::Critical,
                format!("Docker check timed out after {:?}", timeout_duration),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::registry::*;
    use super::*;
    use crate::service::NamingService;

    fn create_registry() -> Arc<InstanceCheckRegistry> {
        let naming_service = Arc::new(NamingService::new());
        Arc::new(InstanceCheckRegistry::with_naming_service(naming_service))
    }

    fn create_tcp_check_config(check_id: &str) -> InstanceCheckConfig {
        InstanceCheckConfig {
            check_id: check_id.to_string(),
            name: format!("TCP check {}", check_id),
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
            timeout: Duration::from_secs(2),
            wire_timeout: None,
            ttl: None,
            success_before_passing: 0,
            failures_before_critical: 0,
            deregister_critical_after: None,
            initial_status: CheckStatus::Passing,
            notes: String::new(),
            service_tags: vec![],
            node: String::new(),
        }
    }

    #[test]
    fn test_registry_task_creation() {
        let registry = create_registry();
        let task = RegistryCheckTask::new("test-check".to_string(), registry);
        assert_eq!(task.check_key(), "test-check");
    }

    #[test]
    fn test_responsible_id_is_the_probed_target_not_the_check_id() {
        let registry = create_registry();

        // Two distinct checks probing the same backend.
        let mut cfg_a = create_tcp_check_config("shard-a");
        cfg_a.ip = "10.0.0.5".to_string();
        cfg_a.port = 8080;
        let mut cfg_b = create_tcp_check_config("shard-b");
        cfg_b.ip = "10.0.0.5".to_string();
        cfg_b.port = 8080;
        registry.register_check(cfg_a);
        registry.register_check(cfg_b);

        let task_a = RegistryCheckTask::new("shard-a".to_string(), registry.clone());
        let task_b = RegistryCheckTask::new("shard-b".to_string(), registry.clone());

        assert_eq!(task_a.responsible_id(), "10.0.0.5:8080");
        assert_eq!(
            task_a.responsible_id(),
            task_b.responsible_id(),
            "checks probing the same target must share one shard key, otherwise the node aggregating them sees only part of the picture",
        );

        // A different target must hash to a different shard, otherwise the
        // gate would concentrate every probe on one node.
        let mut cfg_c = create_tcp_check_config("shard-c");
        cfg_c.ip = "10.0.0.6".to_string();
        cfg_c.port = 8080;
        registry.register_check(cfg_c);
        let task_c = RegistryCheckTask::new("shard-c".to_string(), registry);
        assert_ne!(task_a.responsible_id(), task_c.responsible_id());
    }

    #[test]
    fn test_registry_task_interval_returns_none_when_removed() {
        let registry = create_registry();
        let task = RegistryCheckTask::new("nonexistent".to_string(), registry);
        assert!(
            task.interval().is_none(),
            "Interval should be None for nonexistent check"
        );
    }

    #[test]
    fn test_registry_task_interval_returns_configured_value() {
        let registry = create_registry();
        let config = create_tcp_check_config("interval-test");
        registry.register_check(config);

        let task = RegistryCheckTask::new("interval-test".to_string(), registry);
        assert_eq!(task.interval(), Some(Duration::from_secs(10)));
    }

    #[tokio::test]
    async fn test_registry_task_execute_skips_removed_check() {
        let registry = create_registry();
        // Don't register any check — execute should gracefully skip
        let task = RegistryCheckTask::new("removed-check".to_string(), registry);
        task.execute().await; // Should not panic
    }

    #[tokio::test]
    async fn test_registry_task_execute_skips_ttl_check() {
        let registry = create_registry();
        let mut config = create_tcp_check_config("ttl-skip");
        config.check_type = CheckType::Ttl;
        registry.register_check(config);

        let task = RegistryCheckTask::new("ttl-skip".to_string(), registry.clone());
        task.execute().await;

        // TTL check should not be executed — status unchanged
        let (_, status) = registry.get_check("ttl-skip").unwrap();
        assert_eq!(
            status.status,
            CheckStatus::Passing,
            "TTL check should not be executed by registry task"
        );
    }

    #[tokio::test]
    async fn test_registry_task_execute_skips_none_check() {
        let registry = create_registry();
        let mut config = create_tcp_check_config("none-skip");
        config.check_type = CheckType::None;
        registry.register_check(config);

        let task = RegistryCheckTask::new("none-skip".to_string(), registry.clone());
        task.execute().await;

        let (_, status) = registry.get_check("none-skip").unwrap();
        assert_eq!(
            status.status,
            CheckStatus::Passing,
            "None check should not be executed"
        );
    }

    #[tokio::test]
    async fn test_registry_task_tcp_check_unreachable_host() {
        let registry = create_registry();
        let mut config = create_tcp_check_config("tcp-fail");
        config.tcp_addr = Some("127.0.0.1:19".to_string()); // Port 19 (chargen) — typically not listening
        config.timeout = Duration::from_millis(500);
        config.initial_status = CheckStatus::Passing;
        registry.register_check(config);

        let task = RegistryCheckTask::new("tcp-fail".to_string(), registry.clone());
        task.execute().await;

        let (_, status) = registry.get_check("tcp-fail").unwrap();
        assert_eq!(
            status.status,
            CheckStatus::Critical,
            "TCP check to unreachable host should fail"
        );
        assert!(
            status.output.contains("TCP check"),
            "Output should describe TCP check result"
        );
    }

    #[tokio::test]
    async fn test_registry_task_http_check_unreachable_host() {
        let registry = create_registry();
        let mut config = create_tcp_check_config("http-fail");
        config.check_type = CheckType::Http;
        config.http_url = Some("http://127.0.0.1:19/health".to_string());
        config.timeout = Duration::from_millis(500);
        config.initial_status = CheckStatus::Passing;
        registry.register_check(config);

        let task = RegistryCheckTask::new("http-fail".to_string(), registry.clone());
        task.execute().await;

        let (_, status) = registry.get_check("http-fail").unwrap();
        assert_eq!(
            status.status,
            CheckStatus::Critical,
            "HTTP check to unreachable host should fail"
        );
        assert!(
            status.output.contains("HTTP"),
            "Output should describe HTTP check result"
        );
    }

    #[test]
    fn test_http_status_classification_matches_upstream_consul() {
        assert_eq!(http_status_to_check_status(200), CheckStatus::Passing);
        assert_eq!(http_status_to_check_status(204), CheckStatus::Passing);
        assert_eq!(http_status_to_check_status(301), CheckStatus::Critical);
        assert_eq!(http_status_to_check_status(302), CheckStatus::Critical);
        assert_eq!(http_status_to_check_status(429), CheckStatus::Warning);
        assert_eq!(http_status_to_check_status(500), CheckStatus::Critical);
    }

    #[test]
    fn test_sanitize_db_url_hides_password() {
        assert_eq!(
            sanitize_db_url("mysql://user:secret@host:3306/db"),
            "mysql://user:***@host:3306/db"
        );
    }

    #[test]
    fn test_sanitize_db_url_no_password() {
        assert_eq!(sanitize_db_url("sqlite://data.db"), "sqlite://data.db");
    }

    #[tokio::test]
    async fn test_execute_script_check_exit_zero_is_passing() {
        let (status, _output) =
            execute_script_check(Some("exit 0"), None, Duration::from_secs(5)).await;
        assert_eq!(status, CheckStatus::Passing);
    }

    #[tokio::test]
    async fn test_execute_script_check_exit_one_is_warning() {
        let (status, _output) =
            execute_script_check(Some("exit 1"), None, Duration::from_secs(5)).await;
        assert_eq!(status, CheckStatus::Warning);
    }

    #[tokio::test]
    async fn test_execute_script_check_exit_two_is_critical() {
        let (status, _output) =
            execute_script_check(Some("exit 2"), None, Duration::from_secs(5)).await;
        assert_eq!(status, CheckStatus::Critical);
    }

    #[tokio::test]
    async fn test_execute_script_check_no_script_or_args_is_critical() {
        let (status, output) = execute_script_check(None, None, Duration::from_secs(5)).await;
        assert_eq!(status, CheckStatus::Critical);
        assert!(output.contains("neither script nor args"));
    }

    #[tokio::test]
    async fn test_execute_script_check_empty_args_is_critical() {
        let (status, output) = execute_script_check(None, Some(&[]), Duration::from_secs(5)).await;
        assert_eq!(status, CheckStatus::Critical);
        assert!(output.contains("args array is empty"));
    }

    #[tokio::test]
    async fn test_execute_script_check_with_args_array() {
        let args = vec!["true".to_string()];
        let (status, _output) =
            execute_script_check(None, Some(&args), Duration::from_secs(5)).await;
        assert_eq!(status, CheckStatus::Passing);
    }

    #[tokio::test]
    async fn test_execute_script_check_timeout_is_critical() {
        let (status, output) =
            execute_script_check(Some("sleep 10"), None, Duration::from_millis(200)).await;
        assert_eq!(status, CheckStatus::Critical);
        assert!(output.contains("timed out"));
    }

    #[test]
    fn http_check_client_reuses_verified_client_by_default() {
        assert!(std::ptr::eq(
            http_check_client(false),
            http_check_client(false)
        ));
        assert!(std::ptr::eq(
            http_check_client(true),
            http_check_client(true)
        ));
        assert!(!std::ptr::eq(
            http_check_client(false),
            http_check_client(true)
        ));

        // Guard: certificate verification stays on unless TLSSkipVerify opts out,
        // and `execute_http_check` must reuse the cached clients.
        let prod = include_str!("registry_task.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("production section");
        assert_eq!(prod.matches("danger_accept_invalid_certs(true)").count(), 1);
        let builder = prod
            .find("fn http_check_client")
            .expect("http_check_client")
            ..prod
                .find("async fn execute_http_check")
                .expect("execute_http_check");
        assert_eq!(
            prod[builder.clone()].matches("Client::builder()").count(),
            1,
            "the reqwest client must be built once per verification mode"
        );
        assert!(!prod[builder].contains("danger_accept_invalid_certs(false)"));
    }

    #[test]
    fn script_and_docker_commands_kill_on_drop() {
        let prod = include_str!("registry_task.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("production section");
        let script = prod
            .find("async fn execute_script_check")
            .expect("execute_script_check")
            ..prod
                .find("async fn execute_docker_check")
                .expect("execute_docker_check");
        let docker = prod
            .find("async fn execute_docker_check")
            .expect("execute_docker_check")
            ..prod.find("#[cfg(test)]").unwrap_or(prod.len());
        assert!(
            prod[script].contains(".kill_on_drop(true)"),
            "timed-out script checks must kill the child process"
        );
        assert!(
            prod[docker].contains(".kill_on_drop(true)"),
            "timed-out docker checks must kill the child process"
        );
    }

    #[tokio::test]
    async fn http_check_does_not_reuse_keepalive_after_listener_close() {
        use std::sync::Arc;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;
        use tokio::sync::oneshot;

        let listener = Arc::new(
            TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind local probe listener"),
        );
        let addr = listener.local_addr().expect("local addr");
        let (ready_tx, ready_rx) = oneshot::channel::<()>();
        let (close_tx, close_rx) = oneshot::channel::<()>();
        let listener_for_conn = Arc::clone(&listener);
        let close_listener = tokio::spawn(async move {
            let _ = close_rx.await;
            drop(listener);
        });
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener_for_conn.accept().await.expect("accept probe");
            drop(listener_for_conn);
            let _ = ready_tx.send(());
            // Mirror Go's http.Server.Serve(ln): closing the listener stops
            // accepting new connections, but an already-accepted keep-alive
            // connection keeps serving requests on the same socket.
            let mut buf = [0u8; 1024];
            loop {
                match stream.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                if stream
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: keep-alive\r\n\r\nok",
                    )
                    .await
                    .is_err()
                {
                    break;
                }
            }
        });
        let url = format!("http://{}/health", addr);

        let (status, _) = execute_http_check(&url, Duration::from_secs(2), false).await;
        assert_eq!(status, CheckStatus::Passing);
        ready_rx.await.expect("probe server ready");

        let _ = close_tx.send(());
        close_listener.await.expect("listener close task");
        tokio::time::sleep(Duration::from_millis(50)).await;
        let (status, _) = execute_http_check(&url, Duration::from_secs(2), false).await;
        server.abort();
        assert_eq!(
            status,
            CheckStatus::Critical,
            "HTTP health checks must not pass over a stale keep-alive connection"
        );
    }
}
