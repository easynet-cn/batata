//! Upstream-aligned active health check semantics (Nacos 3.3.1).
//!
//! Upstream anchors:
//! - `IpPortBasedClient.init()` → `HealthCheckTaskV2` for persistent clients
//!   only; ephemeral clients use `ClientBeatCheckTaskV2`.
//! - `HealthCheckTaskV2.doHealthCheck()` reads `ClusterMetadata` on every
//!   tick, so checker type/path/port edits apply to existing tasks.
//! - `HttpHealthCheckProcessor` default `Http.path = ""` → `/`, accepts only
//!   HTTP 200 (`expectedResponseCode = 200`), and calls `checkFailNow` on
//!   transport errors / unexpected status codes.
//! - `TcpHealthCheckProcessor` calls `checkFailNow` on `ConnectException`
//!   (connection refused) and `checkFail` on timeout.

use std::sync::Arc;
use std::time::Duration;

use batata_api::naming::model::Instance;
use batata_naming::healthcheck::config::HealthCheckConfig;
use batata_naming::healthcheck::processor::{
    HealthCheckProcessor, HealthCheckType, HttpHealthCheckProcessor, TcpHealthCheckProcessor,
};
use batata_naming::healthcheck::task::HealthCheckTask;
use batata_naming::service::{ClusterConfig, NamingService};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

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

/// Minimal HTTP echo listener: 200 for `/health`, 503 for `/sick`, 404 for `/`.
async fn spawn_http_echo() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 1024];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("/");
                let status = match path {
                    "/health" => "200 OK",
                    "/sick" => "503 Service Unavailable",
                    _ => "404 Not Found",
                };
                let _ = socket
                    .write_all(
                        format!(
                            "HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        )
                        .as_bytes(),
                    )
                    .await;
            });
        }
    });
    port
}

#[tokio::test]
async fn http_checker_uses_cluster_path_and_requires_200() {
    let port = spawn_http_echo().await;
    let naming = Arc::new(NamingService::new());
    let instance = persistent("127.0.0.1", port as i32);
    naming.register_instance("public", "DEFAULT_GROUP", "svc", instance.clone());

    let mut cfg = ClusterConfig {
        name: "DEFAULT".to_string(),
        health_check_type: "HTTP".to_string(),
        use_instance_port: true,
        ..Default::default()
    };
    cfg.metadata
        .insert("health_check_path".to_string(), "/health".to_string());
    naming
        .create_cluster_config(
            "public",
            "DEFAULT_GROUP",
            "svc",
            "DEFAULT",
            "HTTP",
            0,
            true,
            cfg.metadata.clone(),
        )
        .unwrap();

    let config = Arc::new(HealthCheckConfig::default());
    let mut task = HealthCheckTask::new(
        instance.clone(),
        "public".to_string(),
        "DEFAULT_GROUP".to_string(),
        "svc".to_string(),
        cfg.clone(),
        config.clone(),
        naming.clone(),
        None,
    );
    task.refresh_cluster_config();

    let processor = HttpHealthCheckProcessor::new();
    let ok = task.do_check(&processor).await;
    assert!(ok.success, "configured /health must pass with HTTP 200");

    // Upstream reads ClusterMetadata on every tick: changing the path to
    // `/` (404) or `/sick` (503) must take effect on the existing task.
    cfg.metadata
        .insert("health_check_path".to_string(), "/".to_string());
    naming.update_cluster_metadata(
        "public",
        "DEFAULT_GROUP",
        "svc",
        "DEFAULT",
        cfg.metadata.clone(),
    );
    task.refresh_cluster_config();
    let not_found = task.do_check(&processor).await;
    assert!(!not_found.success);
    assert!(
        not_found.immediate_fail,
        "upstream checkFailNow on unexpected HTTP status"
    );

    cfg.metadata
        .insert("health_check_path".to_string(), "/sick".to_string());
    naming.update_cluster_metadata(
        "public",
        "DEFAULT_GROUP",
        "svc",
        "DEFAULT",
        cfg.metadata.clone(),
    );
    task.refresh_cluster_config();
    let busy = task.do_check(&processor).await;
    assert!(!busy.success);
    assert!(
        !busy.immediate_fail,
        "upstream checkFail (3 consecutive) on HTTP 503"
    );
}

#[tokio::test]
async fn tcp_connection_refused_is_immediate_fail() {
    // Bind then release an ephemeral port so it is reliably refused.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port() as i32;
    drop(listener);

    let result = TcpHealthCheckProcessor::new()
        .check(
            &persistent("127.0.0.1", port),
            &ClusterConfig {
                use_instance_port: true,
                ..Default::default()
            },
        )
        .await;
    assert!(!result.success);
    assert!(
        result.immediate_fail,
        "upstream TcpHealthCheckProcessor catches ConnectException → checkFailNow"
    );
}

#[tokio::test]
async fn cluster_checker_type_change_applies_to_existing_task() {
    let port = spawn_http_echo().await;
    let naming = Arc::new(NamingService::new());
    let instance = persistent("127.0.0.1", port as i32);
    naming.register_instance("public", "DEFAULT_GROUP", "svc", instance.clone());

    let mut task = HealthCheckTask::new(
        instance,
        "public".to_string(),
        "DEFAULT_GROUP".to_string(),
        "svc".to_string(),
        ClusterConfig {
            name: "DEFAULT".to_string(),
            health_check_type: "TCP".to_string(),
            use_instance_port: true,
            ..Default::default()
        },
        Arc::new(HealthCheckConfig::default()),
        naming.clone(),
        None,
    );
    assert_eq!(*task.get_check_type(), HealthCheckType::Tcp);

    let mut cfg = ClusterConfig {
        name: "DEFAULT".to_string(),
        health_check_type: "HTTP".to_string(),
        use_instance_port: true,
        ..Default::default()
    };
    cfg.metadata
        .insert("health_check_path".to_string(), "/health".to_string());
    naming
        .create_cluster_config(
            "public",
            "DEFAULT_GROUP",
            "svc",
            "DEFAULT",
            "HTTP",
            0,
            true,
            cfg.metadata,
        )
        .unwrap();
    task.refresh_cluster_config();
    assert_eq!(*task.get_check_type(), HealthCheckType::Http);

    let result = task.do_check(&HttpHealthCheckProcessor::new()).await;
    assert!(result.success, "refreshed HTTP /health probe must pass");

    // Minor sleep keeps the test honest about the async echo listener lifetime.
    tokio::time::sleep(Duration::from_millis(1)).await;
}
