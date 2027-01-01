//! Fuzzy Watch Functional Tests
//!
//! Tests config and naming fuzzy watch with initial key sync.

mod common;

use batata_client::config::{
    fuzzy_watch::{ConfigFuzzyWatchEvent, ConfigFuzzyWatchListener, ConfigFuzzyWatchService},
    BatataConfigService,
};
use batata_client::naming::fuzzy_watch::{
    NamingFuzzyWatchEvent, NamingFuzzyWatchListener,
};
use std::sync::{
    atomic::{AtomicU32, Ordering},
    Arc,
};

const TENANT: &str = "public";
const GROUP: &str = "DEFAULT_GROUP";

struct CountFuzzyListener {
    count: Arc<AtomicU32>,
}

impl ConfigFuzzyWatchListener for CountFuzzyListener {
    fn on_change(&self, _event: ConfigFuzzyWatchEvent) {
        self.count.fetch_add(1, Ordering::SeqCst);
    }
}

struct CountNamingFuzzyListener {
    count: Arc<AtomicU32>,
}

impl NamingFuzzyWatchListener for CountNamingFuzzyListener {
    fn on_change(&self, _event: NamingFuzzyWatchEvent) {
        self.count.fetch_add(1, Ordering::SeqCst);
    }
}

#[tokio::test]
async fn test_config_fuzzy_watch_with_keys() {
    common::init_tracing();
    let grpc = common::create_config_grpc_client().await.unwrap();
    let config_svc = BatataConfigService::new(grpc.clone());
    let fuzzy_svc = Arc::new(ConfigFuzzyWatchService::new(grpc.clone()));
    fuzzy_svc.register_push_handlers();

    let id = common::test_id();
    let data_id1 = format!("fz-cfg1-{}", id);
    let data_id2 = format!("fz-cfg2-{}", id);

    // Pre-create configs
    config_svc
        .publish_config(&data_id1, GROUP, TENANT, "v1")
        .await
        .unwrap();
    config_svc
        .publish_config(&data_id2, GROUP, TENANT, "v2")
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;

    let count = Arc::new(AtomicU32::new(0));

    // Watch with pattern — should return initial matching keys
    let pattern = format!("{}>>{}>>*", TENANT, GROUP);
    let keys = fuzzy_svc
        .watch_with_keys(
            &pattern,
            Arc::new(CountFuzzyListener { count }),
            std::time::Duration::from_secs(10),
        )
        .await
        .unwrap();

    // Should contain our test configs (and possibly others)
    assert!(!keys.is_empty(), "Should return initial matched keys");

    // Cleanup
    config_svc
        .remove_config(&data_id1, GROUP, TENANT)
        .await
        .unwrap();
    config_svc
        .remove_config(&data_id2, GROUP, TENANT)
        .await
        .unwrap();
    config_svc.shutdown().await;
}

/// Unified `BatataClient` must expose both fuzzy watch services and register
/// their push handlers once on the shared gRPC connections.
#[tokio::test]
async fn test_fuzzy_watch_services_via_unified_client() {
    common::init_tracing();
    let config = batata_client::ClientConfig::new(common::SERVER_ADDR.as_str())
        .with_auth(common::USERNAME.as_str(), common::PASSWORD.as_str());
    let mut client = batata_client::BatataClient::new(config).await.unwrap();

    let config_fuzzy = client.config_fuzzy_watch_service().await.unwrap();
    let pattern = format!("{}>>{}>>*", TENANT, GROUP);
    config_fuzzy
        .watch(
            &pattern,
            Arc::new(CountFuzzyListener {
                count: Arc::new(AtomicU32::new(0)),
            }),
        )
        .await
        .unwrap();
    config_fuzzy.unwatch(&pattern).await.unwrap();

    let naming_fuzzy = client.naming_fuzzy_watch_service().await.unwrap();
    naming_fuzzy
        .watch(
            TENANT,
            GROUP,
            "unified-fz-*",
            Arc::new(CountNamingFuzzyListener {
                count: Arc::new(AtomicU32::new(0)),
            }),
        )
        .await
        .unwrap();
    naming_fuzzy
        .unwatch(TENANT, GROUP, "unified-fz-*")
        .await
        .unwrap();

    client.shutdown();
}
