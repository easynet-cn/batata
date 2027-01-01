//! Route-level test for the console agent API.
//!
//! Covers what the service-level test cannot: that the lifecycle endpoints are
//! registered on the console scope (`/v3/console/ai/agents`, distinct from the
//! A2A registry's `/ai/a2a`), and that writes accept the form-encoded bodies
//! the Nacos console UI sends.
//!
//! Runs on the embedded backend; set `DATABASE_URL` to run the same cases
//! against a real database. See `common/ai_store.rs`.

#[path = "common/ai_store.rs"]
mod ai_store;

use std::sync::Arc;

use actix_web::http::StatusCode;
use actix_web::{App, test, web};
use ai_store::TestStore;
use batata_ai::A2aServerOperationService;
use batata_common::{ClusterHealthSummary, ClusterManager, ExtendedMemberInfo};
use batata_persistence::PersistenceService;
use batata_server_common::model::app_state::AppState;
use batata_server_common::model::config::Configuration;

const NAME: &str = "console-route-agent";

/// Cluster manager stub. The agent routes never touch cluster state.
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
        unimplemented!("not used by the console agent routes")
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

/// Build an actix app exposing the real console agent routes.
async fn build_app(
    store: Arc<dyn PersistenceService>,
    svc: Arc<A2aServerOperationService>,
) -> impl actix_web::dev::Service<
    actix_http::Request,
    Response = actix_web::dev::ServiceResponse,
    Error = actix_web::Error,
> {
    let mut configuration = Configuration::default();
    configuration.typed.core.auth.console.enabled = false;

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

    let app_state = Arc::new(AppState {
        configuration,
        cluster_manager: None,
        config_subscriber_manager: subscriber,
        console_datasource,
        oauth_service: None,
        auth_plugin: None,
        persistence: Some(store),
        auth_data: None,
        health_check_manager: None,
        raft_node: None,
        server_status: Arc::new(batata_server_common::ServerStatusManager::new()),
        control_plugin: None,
        encryption_service: None,
        plugin_state_providers: vec![],
        plugin_manager: None,
        log_level_setter: None,
        connection_manager: Arc::new(std::sync::OnceLock::new()),
    });

    let agents: Arc<dyn batata_common::A2aAgentService> = svc;

    test::init_service(
        App::new()
            .app_data(web::Data::from(app_state))
            .app_data(web::Data::new(agents))
            // Mounted exactly as the server does: console routes live under
            // `/v3/console`, and the module adds its own `/ai/...` prefix.
            .service(
                web::scope("/v3/console")
                    .service(batata_console::v3::ai_agent::routes())
                    .service(batata_console::v3::ai_a2a::routes()),
            ),
    )
    .await
}

async fn setup() -> (TestStore, Arc<A2aServerOperationService>) {
    let store = TestStore::open().await;
    let svc = Arc::new(A2aServerOperationService::new(store.store()));
    (store, svc)
}

/// Register the agent under test.
///
/// Unlike Skill and Prompt, an agent draft is a *new version of an existing
/// agent*, so the agent must exist before `/draft` can succeed.
async fn register(svc: &A2aServerOperationService) {
    let card = batata_common::model::ai::a2a::AgentCard {
        name: NAME.to_string(),
        display_name: NAME.to_string(),
        description: String::new(),
        version: "1.0.0".to_string(),
        url: String::new(),
        protocol_version: String::new(),
        capabilities: Default::default(),
        skills: vec![],
        default_input_modes: vec![],
        default_output_modes: vec![],
        preferred_transport: None,
        provider: None,
        documentation_url: None,
        icon_url: None,
        supports_authenticated_extended_card: None,
        metadata: std::collections::HashMap::new(),
        tags: vec![],
        ..Default::default()
    };
    svc.register_agent(&card, "public", "manual")
        .await
        .expect("register agent");
}

/// POST a form-encoded body, as the console UI does for every write.
async fn post_form<S>(app: &S, uri: &str, form: &str) -> (StatusCode, String)
where
    S: actix_web::dev::Service<
            actix_http::Request,
            Response = actix_web::dev::ServiceResponse,
            Error = actix_web::Error,
        >,
{
    let req = test::TestRequest::post()
        .uri(uri)
        .insert_header(("content-type", "application/x-www-form-urlencoded"))
        .set_payload(form.to_string())
        .to_request();
    let resp = test::call_service(app, req).await;
    let status = resp.status();
    let body = test::read_body(resp).await;
    (status, String::from_utf8_lossy(&body).to_string())
}

/// POST or PUT a form-encoded body, as the console UI does for every write.
async fn put_form<S>(app: &S, uri: &str, form: &str) -> (StatusCode, String)
where
    S: actix_web::dev::Service<
            actix_http::Request,
            Response = actix_web::dev::ServiceResponse,
            Error = actix_web::Error,
        >,
{
    let req = test::TestRequest::put()
        .uri(uri)
        .insert_header(("content-type", "application/x-www-form-urlencoded"))
        .set_payload(form.to_string())
        .to_request();
    let resp = test::call_service(app, req).await;
    let status = resp.status();
    let body = test::read_body(resp).await;
    (status, String::from_utf8_lossy(&body).to_string())
}

/// The agent lifecycle is reachable on `/v3/console/ai/agents`, and the review
/// gate is enforced.
#[actix_web::test]
async fn draft_lifecycle_over_console_http() {
    let (store, svc) = setup().await;
    store.clean(NAME).await;
    register(&svc).await;
    let app = build_app(store.store(), svc.clone()).await;

    let base = "/v3/console/ai/agents";

    let (status, body) = post_form(
        &app,
        &format!("{base}/draft"),
        &format!("agentName={NAME}&version=2.0.0"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create draft failed: {body}");
    println!("ok: POST draft (form-encoded)");

    // A draft cannot be published before it is submitted.
    let (status, _) = post_form(
        &app,
        &format!("{base}/publish"),
        &format!("agentName={NAME}&version=2.0.0"),
    )
    .await;
    assert!(
        status.is_client_error(),
        "publishing an unsubmitted draft must be refused, got {status}"
    );
    println!("ok: publish refused before submit");

    // submit → publish works.
    let (status, body) = post_form(
        &app,
        &format!("{base}/submit"),
        &format!("agentName={NAME}&version=2.0.0"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "submit failed: {body}");

    let (status, body) = post_form(
        &app,
        &format!("{base}/publish"),
        &format!("agentName={NAME}&version=2.0.0"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "publish failed: {body}");
    println!("ok: submit then publish");

    store.clean(NAME).await;
}

/// `PUT /` replaces every writable field of one agent on the console surface,
/// matching upstream `ConsoleAgentController.updateAgent`.
#[actix_web::test]
async fn agent_is_updatable_over_console_http() {
    let (store, svc) = setup().await;
    store.clean(NAME).await;
    register(&svc).await;
    let app = build_app(store.store(), svc.clone()).await;

    let base = "/v3/console/ai/agents";
    let (status, body) = put_form(
        &app,
        base,
        &format!("agentName={NAME}&version=1.0.0&displayName=Renamed&description=updated"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "update failed: {body}");

    // The updated description must be visible on a subsequent read.
    let req = test::TestRequest::get()
        .uri(&format!("{base}?agentName={NAME}&version=1.0.0"))
        .to_request();
    let resp = test::call_service(&app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = String::from_utf8_lossy(&test::read_body(resp).await).to_string();
    assert!(
        body.contains("updated"),
        "updated description must survive the round trip: {body}"
    );
    println!("ok: PUT / updates the agent");

    store.clean(NAME).await;
}

/// `PUT /draft` replaces the content of one exact draft on the console surface.
#[actix_web::test]
async fn draft_is_updatable_over_console_http() {
    let (store, svc) = setup().await;
    store.clean(NAME).await;
    register(&svc).await;
    let app = build_app(store.store(), svc.clone()).await;

    let base = "/v3/console/ai/agents";
    let (status, body) = post_form(
        &app,
        &format!("{base}/draft"),
        &format!("agentName={NAME}&version=2.0.0&description=drafted"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create draft failed: {body}");

    let (status, body) = put_form(
        &app,
        &format!("{base}/draft"),
        &format!("agentName={NAME}&version=2.0.0&description=revised"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "update draft failed: {body}");

    let req = test::TestRequest::get()
        .uri(&format!("{base}/version?agentName={NAME}&version=2.0.0"))
        .to_request();
    let resp = test::call_service(&app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = String::from_utf8_lossy(&test::read_body(resp).await).to_string();
    assert!(
        body.contains("revised"),
        "revised draft description must survive the round trip: {body}"
    );
    println!("ok: PUT /draft updates the draft");

    store.clean(NAME).await;
}

/// Versions are listed on the console scope.
#[actix_web::test]
async fn versions_are_listable_over_console_http() {
    let (store, svc) = setup().await;
    store.clean(NAME).await;
    register(&svc).await;
    let app = build_app(store.store(), svc.clone()).await;

    let (status, body) = post_form(
        &app,
        "/v3/console/ai/agents/draft",
        &format!("agentName={NAME}&version=3.0.0"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create draft failed: {body}");

    let req = test::TestRequest::get()
        .uri(&format!("/v3/console/ai/agents/versions?agentName={NAME}"))
        .to_request();
    let resp = test::call_service(&app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = String::from_utf8_lossy(&test::read_body(resp).await).to_string();
    assert!(body.contains("3.0.0"), "must list the draft: {body}");
    assert!(
        body.contains("1.0.0"),
        "must list the registered version: {body}"
    );
    println!("ok: versions listed");

    store.clean(NAME).await;
}

/// `GET /runtime-endpoints` is part of the console Agent contract — nacos pins
/// it in `agent-console-source-contract.test.ts`, which asserts the next
/// console exposes `getRuntimeEndpoints`.
///
/// This covers the route being mounted, and its behaviour with no endpoint
/// backend: it must fail rather than answer with an empty snapshot, because an
/// empty snapshot is indistinguishable from an agent that has no endpoints.
#[actix_web::test]
async fn runtime_endpoints_fail_loudly_without_an_endpoint_backend() {
    let (store, svc) = setup().await;
    store.clean(NAME).await;
    register(&svc).await;
    let app = build_app(store.store(), svc.clone()).await;

    let req = test::TestRequest::get()
        .uri(&format!(
            "/v3/console/ai/agents/runtime-endpoints?agentName={NAME}&version=1.0.0&protocol=JSONRPC"
        ))
        .to_request();
    let resp = test::call_service(&app, req).await;
    // 404 would mean the route is not mounted at all; that is the failure this
    // guards against.
    assert_ne!(
        resp.status(),
        StatusCode::NOT_FOUND,
        "runtime-endpoints must be mounted"
    );
    assert!(
        resp.status().is_client_error(),
        "must refuse rather than report an empty snapshot, got {}",
        resp.status()
    );
    let body = String::from_utf8_lossy(&test::read_body(resp).await).to_string();
    assert!(
        body.contains("endpoint service"),
        "must explain why: {body}"
    );
    println!("ok: runtime-endpoints refuses without an endpoint backend");

    store.clean(NAME).await;
}

/// GA's `ConsoleA2aController.listAgentVersions` also answers with
/// `Result<List<a2a.AgentVersionDetail>>`. The legacy console A2A route shares
/// the paged ARD service, so it needs the same array projection as the admin
/// route; this guards that endpoint's wire shape at the route level.
#[actix_web::test]
async fn console_a2a_version_list_returns_a_ga_array() {
    let (store, svc) = setup().await;
    store.clean(NAME).await;
    register(&svc).await;
    let app = build_app(store.store(), svc.clone()).await;

    let req = test::TestRequest::get()
        .uri(&format!(
            "/v3/console/ai/a2a/version/list?agentName={NAME}&namespaceId=public"
        ))
        .to_request();
    let resp = test::call_service(&app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body: serde_json::Value = test::read_body_json(resp).await;
    assert_eq!(body["code"], 0, "unexpected envelope: {body}");
    assert!(
        body["data"].is_array(),
        "GA expects Result.data to be an array: {body}"
    );
    assert!(
        body["data"].get("pageItems").is_none(),
        "an ARD Page leaked into the legacy console A2A endpoint: {body}"
    );
    let items = body["data"].as_array().expect("data is an array");
    assert!(!items.is_empty(), "the registered version must be listed");
    assert_eq!(items[0]["version"], "1.0.0");
    // Upstream GA console emits `latest` / `createdAt` / `updatedAt`; the extra
    // `isLatest` spelling is only for the Rust maintainer client on admin routes.
    assert_eq!(items[0]["latest"], true);
    assert!(items[0].get("createdAt").is_some());
    assert!(items[0].get("updatedAt").is_some());
    assert!(items[0].get("isLatest").is_none());

    store.clean(NAME).await;
}

/// Upstream's `/v3/console/ai/a2a/list` projects `versionDetails` from the
/// version rows, so each online version carries RFC3339 `createdAt` /
/// `updatedAt` rather than the empty timestamps of the denormalised
/// `version_info.online_versions` index.
#[actix_web::test]
async fn console_a2a_list_versions_carry_timestamps() {
    let (store, svc) = setup().await;
    store.clean(NAME).await;
    register(&svc).await;
    let app = build_app(store.store(), svc.clone()).await;

    let req = test::TestRequest::get()
        .uri(&format!(
            "/v3/console/ai/a2a/list?namespaceId=public&agentName={NAME}&search=blur&pageNo=1&pageSize=10"
        ))
        .to_request();
    let resp = test::call_service(&app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body: serde_json::Value = test::read_body_json(resp).await;
    assert_eq!(body["code"], 0, "unexpected envelope: {body}");
    let items = body["data"]["pageItems"].as_array().expect("pageItems");
    assert_eq!(items.len(), 1, "unexpected pageItems: {body}");
    let details = items[0]["versionDetails"]
        .as_array()
        .expect("versionDetails");
    assert_eq!(details.len(), 1, "unexpected versionDetails: {body}");
    assert_eq!(details[0]["version"], "1.0.0");
    assert_eq!(details[0]["latest"], true);
    assert!(
        !details[0]["createdAt"]
            .as_str()
            .unwrap_or_default()
            .is_empty(),
        "createdAt must come from the version row: {body}"
    );
    assert!(
        !details[0]["updatedAt"]
            .as_str()
            .unwrap_or_default()
            .is_empty(),
        "updatedAt must come from the version row: {body}"
    );
    assert!(details[0].get("isLatest").is_none());

    store.clean(NAME).await;
}
