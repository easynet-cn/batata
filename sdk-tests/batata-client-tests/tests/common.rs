//! Shared test utilities for batata-client functional tests.
//!
//! All tests require a running Nacos-compatible server (batata or upstream
//! Nacos). Start batata with: ./scripts/startup.sh -m standalone -p embedded
//! Init admin: ./scripts/init-admin.sh
//!
//! Target selection (defaults match the existing matrix):
//! - `BATATA_SDK_SERVER`: host:port, default `127.0.0.1:8848`
//! - `BATATA_SDK_USERNAME` / `BATATA_SDK_PASSWORD`: default `nacos` / `nacos`

// Each integration test file is compiled as its own crate with `mod common;`.
// Helpers are consumed on demand, so unused ones are expected here.
#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};

use batata_client::{
    grpc::{GrpcClient, GrpcClientConfig},
    http::{BatataHttpClient, HttpClientConfig},
};

/// Server host:port under test; overridable for upstream Nacos A/B runs.
pub static SERVER_ADDR: LazyLock<String> = LazyLock::new(|| {
    std::env::var("BATATA_SDK_SERVER").unwrap_or_else(|_| "127.0.0.1:8848".to_string())
});
/// Base HTTP URL under test, derived from `SERVER_ADDR`.
pub static SERVER_URL: LazyLock<String> = LazyLock::new(|| format!("http://{}", *SERVER_ADDR));
pub static USERNAME: LazyLock<String> =
    LazyLock::new(|| std::env::var("BATATA_SDK_USERNAME").unwrap_or_else(|_| "nacos".to_string()));
pub static PASSWORD: LazyLock<String> =
    LazyLock::new(|| std::env::var("BATATA_SDK_PASSWORD").unwrap_or_else(|_| "nacos".to_string()));
pub static CONTEXT_PATH: LazyLock<String> = LazyLock::new(|| {
    let raw = std::env::var("BATATA_SDK_CONTEXT_PATH").unwrap_or_else(|_| "/nacos".to_string());
    if raw.is_empty() || raw == "/" {
        String::new()
    } else {
        format!("/{}", raw.trim_matches('/'))
    }
});

/// Create an HTTP client with auth
pub async fn create_http_client() -> anyhow::Result<BatataHttpClient> {
    let config = HttpClientConfig::new(SERVER_URL.as_str())
        .with_auth(USERNAME.as_str(), PASSWORD.as_str())
        .with_timeouts(5000, 30000);
    BatataHttpClient::new(config).await
}

/// Create a gRPC client for config module
pub async fn create_config_grpc_client() -> anyhow::Result<Arc<GrpcClient>> {
    let config = GrpcClientConfig {
        server_addrs: vec![SERVER_ADDR.clone()],
        username: USERNAME.clone(),
        password: PASSWORD.clone(),
        module: "config".to_string(),
        labels: HashMap::new(),
        ..Default::default()
    };
    let client = Arc::new(GrpcClient::new(config)?);
    client.connect().await?;
    Ok(client)
}

/// Create a config service with push handlers registered
pub async fn create_config_service(
) -> anyhow::Result<Arc<batata_client::config::BatataConfigService>> {
    let grpc = create_config_grpc_client().await?;
    let svc = Arc::new(batata_client::config::BatataConfigService::new(grpc));
    svc.register_push_handlers();
    Ok(svc)
}

/// Create a gRPC client for naming module
pub async fn create_naming_grpc_client() -> anyhow::Result<Arc<GrpcClient>> {
    let config = GrpcClientConfig {
        server_addrs: vec![SERVER_ADDR.clone()],
        username: USERNAME.clone(),
        password: PASSWORD.clone(),
        module: "naming".to_string(),
        labels: HashMap::new(),
        ..Default::default()
    };
    let client = Arc::new(GrpcClient::new(config)?);
    client.connect().await?;
    Ok(client)
}

/// Create a naming service with push handlers registered
pub async fn create_naming_service(
) -> anyhow::Result<Arc<batata_client::naming::BatataNamingService>> {
    let grpc = create_naming_grpc_client().await?;
    let svc = Arc::new(batata_client::naming::BatataNamingService::new(grpc));
    svc.register_push_handlers();
    Ok(svc)
}

/// Generate a unique test ID to avoid collisions
pub fn test_id() -> String {
    uuid::Uuid::new_v4().to_string()[..8].to_string()
}

/// Init tracing for test output
pub fn init_tracing() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter("batata_client=debug,info")
        .with_test_writer()
        .try_init();
}
