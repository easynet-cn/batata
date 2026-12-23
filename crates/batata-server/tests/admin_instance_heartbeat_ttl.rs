//! V3 admin instance registration must record ephemeral heartbeats, matching
//! upstream Nacos `InstanceControllerV3.register` → `ClientBeatCheckTaskV2`.
//!
//! Upstream anchor: `naming/src/main/java/com/alibaba/nacos/naming/controllers/v3/
//! InstanceControllerV3.java:103-120` registers through `instanceService.registerInstance`,
//! which creates an `IpPortBasedClient` and schedules `ClientBeatCheckTaskV2`.
//! Without an initial heartbeat timestamp the v3-admin-registered ephemeral
//! instance never expires. The v2 OpenAPI path (`api/v2/instance.rs`) already
//! calls `record_heartbeat`; this pins parity for both v3 register and delete.

#[path = "common/ai_store.rs"]
#[allow(dead_code)]
mod ai_store;

use std::sync::Arc;
use std::time::Duration;

use actix_web::{App, test, web};
use ai_store::TestStore;
use batata_common::{ClusterHealthSummary, ClusterManager, ExtendedMemberInfo};
use batata_naming::healthcheck::HealthCheckManager;
use batata_naming::healthcheck::config::HealthCheckConfig;
use batata_persistence::PersistenceService;
use batata_server_common::model::app_state::AppState;
use batata_server_common::model::config::Configuration;
use serde_json::{Value, json};

struct StubClusterManager;

impl ClusterManager for StubClusterManager {
    fn is_standalone(&self) -> bool {
        true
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
        1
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
        unimplemented!("not used by admin naming writes")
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

struct Harness<S> {
    app: S,
    naming: Arc<batata_naming::NamingService>,
    hc_manager: Arc<HealthCheckManager>,
}

async fn build_app(
    store: Arc<dyn PersistenceService>,
) -> Harness<
    impl actix_web::dev::Service<
        actix_http::Request,
        Response = actix_web::dev::ServiceResponse,
        Error = actix_web::Error,
    >,
> {
    let mut configuration = Configuration::default();
    configuration.typed.core.auth.console.enabled = false;
    configuration.typed.core.auth.admin.enabled = false;

    let subscriber: Arc<dyn batata_common::ConfigSubscriptionService> =
        Arc::new(batata_core::ConfigSubscriberManager::new());
    let cluster: Arc<dyn ClusterManager> = Arc::new(StubClusterManager);
    let console_datasource = Arc::new(batata_console::datasource::local::LocalDataSource::new(
        store.clone(),
        cluster,
        subscriber.clone(),
        configuration.clone(),
        None,
        vec![],
    ));

    let naming = Arc::new(batata_naming::service::NamingService::new());
    let config = Arc::new(HealthCheckConfig {
        heartbeat_interval_secs: 1,
        ttl_monitor_interval_secs: 1,
        deregister_monitor_interval_secs: 1,
        ..Default::default()
    });
    let hc_manager = Arc::new(HealthCheckManager::new(
        naming.clone(),
        config,
        true,
        None,
        None,
        None,
    ));

    let app_state = Arc::new(AppState {
        configuration,
        cluster_manager: None,
        config_subscriber_manager: subscriber,
        console_datasource,
        oauth_service: None,
        auth_plugin: None,
        persistence: Some(store),
        auth_data: None,
        health_check_manager: Some(hc_manager.clone()),
        raft_node: None,
        server_status: Arc::new(batata_server_common::ServerStatusManager::new()),
        control_plugin: None,
        encryption_service: None,
        plugin_state_providers: vec![],
        plugin_manager: None,
        log_level_setter: None,
        connection_manager: Arc::new(std::sync::OnceLock::new()),
    });

    let naming_provider: Arc<dyn batata_api::naming::NamingServiceProvider> = naming.clone();
    let app = test::init_service(
        App::new()
            .app_data(web::Data::from(app_state))
            .app_data(web::Data::new(naming_provider))
            .service(
                web::scope("/v3/admin").service(batata_naming::api::v3::admin::route::routes()),
            ),
    )
    .await;

    Harness {
        app,
        naming,
        hc_manager,
    }
}

async fn call<S>(app: &S, req: actix_http::Request) -> (actix_web::http::StatusCode, Value)
where
    S: actix_web::dev::Service<
            actix_http::Request,
            Response = actix_web::dev::ServiceResponse,
            Error = actix_web::Error,
        >,
{
    let resp = test::call_service(app, req).await;
    let status = resp.status();
    let body = test::read_body(resp).await;
    (
        status,
        serde_json::from_slice::<Value>(&body).unwrap_or(Value::Null),
    )
}

fn instances(naming: &batata_naming::NamingService) -> Vec<batata_api::naming::model::Instance> {
    naming
        .get_instances_snapshot("public", "DEFAULT_GROUP", "heartbeat-svc", "", false)
        .into_iter()
        .map(|arc| (*arc).clone())
        .collect()
}

/// Remove the guard that calls `record_heartbeat` in the v3 admin register
/// handler, and this test fails: the instance stays healthy forever.
#[actix_web::test]
async fn v3_admin_ephemeral_register_records_heartbeat_and_expires() {
    let ts = TestStore::open().await;
    let h = build_app(ts.store()).await;

    // Zero timeouts let the real checker loops decide the outcome by
    // "any elapsed time at all" rather than racing the clock.
    let uri = "/v3/admin/ns/instance?namespaceId=public&groupName=DEFAULT_GROUP\
        &serviceName=heartbeat-svc&ip=10.0.0.7&port=8080&clusterName=DEFAULT\
        &ephemeral=true&healthy=true&enabled=true\
        &metadata=%7B%22preserved.heart.beat.timeout%22%3A%220%22%2C%22preserved.ip.delete.timeout%22%3A%220%22%7D";
    let (status, body) = call(&h.app, test::TestRequest::post().uri(uri).to_request()).await;
    assert_eq!(status, 200, "v3 admin register: {body}");
    assert_eq!(body["code"], json!(0), "v3 admin register: {body}");
    assert_eq!(instances(&h.naming).len(), 1);
    assert_eq!(h.hc_manager.unhealthy_checker().get_tracked_count(), 1);

    // Drive the manager's real checker loops over the shared heartbeat map.
    let hc = h.hc_manager.clone();
    let task = tokio::spawn(async move {
        hc.unhealthy_checker().start().await;
    });
    tokio::time::sleep(Duration::from_millis(1500)).await;
    task.abort();

    assert!(
        !instances(&h.naming)[0].healthy,
        "v3-admin ephemeral instance must be marked unhealthy after heartbeat timeout"
    );

    let hc = h.hc_manager.clone();
    let task = tokio::spawn(async move {
        hc.expired_checker().start().await;
    });
    tokio::time::sleep(Duration::from_millis(1500)).await;
    task.abort();

    assert!(
        instances(&h.naming).is_empty(),
        "v3-admin ephemeral instance must be deleted after ipDeleteTimeout"
    );
}

/// Removing the `remove_heartbeat` call on v3 admin deregister leaves stale
/// heartbeat tracking behind and is caught here.
#[actix_web::test]
async fn v3_admin_deregister_removes_heartbeat_tracking() {
    let ts = TestStore::open().await;
    let h = build_app(ts.store()).await;

    let uri = "/v3/admin/ns/instance?namespaceId=public&groupName=DEFAULT_GROUP\
        &serviceName=heartbeat-svc&ip=10.0.0.8&port=8080&clusterName=DEFAULT&ephemeral=true";
    let (status, body) = call(&h.app, test::TestRequest::post().uri(uri).to_request()).await;
    assert_eq!(status, 200, "v3 admin register: {body}");
    assert_eq!(h.hc_manager.unhealthy_checker().get_tracked_count(), 1);

    let (status, body) = call(&h.app, test::TestRequest::delete().uri(uri).to_request()).await;
    assert_eq!(status, 200, "v3 admin deregister: {body}");
    assert_eq!(instances(&h.naming).len(), 0);
    assert_eq!(h.hc_manager.unhealthy_checker().get_tracked_count(), 0);
}
