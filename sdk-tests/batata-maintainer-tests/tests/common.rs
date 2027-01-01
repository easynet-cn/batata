//! Shared test utilities for batata-maintainer functional tests.
//!
//! Target selection (defaults match the existing matrix):
//! - `BATATA_SDK_SERVER`: host:port, default `127.0.0.1:8848`
//! - `BATATA_SDK_USERNAME` / `BATATA_SDK_PASSWORD`: default `nacos` / `nacos`
//! - `BATATA_SDK_CONTEXT_PATH`: default `/nacos` (upstream Nacos 3.3.x may use
//!   an empty context path when its console and server APIs share port 8848)
#![allow(dead_code)] // Each test binary only uses part of this shared module.

use std::sync::{Arc, LazyLock};

use batata_client::{
    api::BatataApiClient,
    grpc::GrpcClient,
    http::{BatataHttpClient, HttpClientConfig},
};

pub static SERVER_ADDR: LazyLock<String> = LazyLock::new(|| {
    std::env::var("BATATA_SDK_SERVER").unwrap_or_else(|_| "127.0.0.1:8848".to_string())
});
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
/// Login endpoint derived from `CONTEXT_PATH`.
pub static AUTH_ENDPOINT: LazyLock<String> =
    LazyLock::new(|| format!("{}/v3/auth/user/login", *CONTEXT_PATH));

pub async fn create_api_client() -> anyhow::Result<BatataApiClient> {
    let config = HttpClientConfig::new(SERVER_URL.as_str())
        .with_auth(USERNAME.as_str(), PASSWORD.as_str())
        .with_context_path(CONTEXT_PATH.as_str())
        .with_auth_endpoint(AUTH_ENDPOINT.as_str())
        .with_timeouts(5000, 30000);
    let http = BatataHttpClient::new(config).await?;
    Ok(BatataApiClient::new(http))
}

/// Return the server-assigned id of a connected gRPC client.
pub async fn grpc_client_id(grpc: &Arc<GrpcClient>) -> String {
    let guard = grpc.connection_ref().read().await;
    guard
        .as_ref()
        .expect("gRPC client must be connected before introspection")
        .connection_id()
        .to_string()
}

/// Wait until our own gRPC connection is visible in the admin client list.
///
/// Tests in this binary run in parallel. `client_list` is an unordered snapshot
/// of the node-local `ConnectionManager`; another test's live entry can be
/// removed by bi-stream close between the list and detail requests, producing
/// `404 / 20004`. Always query the id of the connection held by this test.
pub async fn wait_for_visible_client(api: &BatataApiClient, grpc: &Arc<GrpcClient>) -> String {
    let client_id = grpc_client_id(grpc).await;
    for _ in 0..20 {
        let listed = api.client_list().await.unwrap();
        if listed.client_ids.iter().any(|id| id == &client_id) {
            return client_id;
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    panic!("gRPC client {client_id} did not appear in client_list within 10s");
}

/// Wait until strict readiness reports ready.
///
/// `/v3/admin/core/state/readiness` intentionally returns 503 while a Raft
/// node has applied fewer logs than it has received (`last_applied <
/// last_log`), for example in the short window after a leader transfer appends
/// its first entry. Tests run against a live 3-node cluster, so a single-shot
/// readiness probe can land in that window even though the server converges a
/// moment later. Poll with a bounded deadline instead of weakening the
/// server-side health check. The assertion stays real: a readiness endpoint
/// that never turns ready still fails this helper.
pub async fn wait_for_readiness(api: &BatataApiClient) -> bool {
    for _ in 0..40 {
        if api.readiness().await.is_ok() {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    false
}

pub fn test_id() -> String {
    uuid::Uuid::new_v4().to_string()[..8].to_string()
}

pub fn init_tracing() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter("info")
        .with_test_writer()
        .try_init();
}
