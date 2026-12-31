//! Upstream Nacos 3.3.1 config field/processing parity tests.
//!
//! These drive the real production v3 admin / v3 client HTTP routes against
//! the embedded persistence backend, covering the differences found in the
//! comprehensive Nacos-vs-batata config audit.

#[path = "common/ai_store.rs"]
mod ai_store;

use std::sync::Arc;

use actix_web::{App, test, web};
use ai_store::TestStore;
use batata_common::{ClusterHealthSummary, ClusterManager, ExtendedMemberInfo};
use batata_config::ConfigChangeNotifier;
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
        unimplemented!("not used by config parity tests")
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

type ServiceResponse = actix_web::dev::ServiceResponse;
type ServiceError = actix_web::Error;

async fn build_app(
    store: Arc<dyn PersistenceService>,
) -> impl actix_web::dev::Service<actix_http::Request, Response = ServiceResponse, Error = ServiceError>
{
    let mut configuration = Configuration::default();
    configuration.typed.core.auth.enabled = false;
    configuration.typed.core.auth.admin.enabled = false;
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

    test::init_service(
        App::new()
            .app_data(web::Data::from(app_state))
            .app_data(web::Data::new(Arc::new(ConfigChangeNotifier::new())))
            .service(
                web::scope("/nacos/v3/admin")
                    .service(batata_config::api::v3::admin::route::routes()),
            )
            .service(
                web::scope("/nacos/v3/client/cs")
                    .service(batata_config::api::v3::client::config::routes()),
            ),
    )
    .await
}

async fn call<S>(app: &S, req: actix_http::Request) -> (u16, Value, actix_http::header::HeaderMap)
where
    S: actix_web::dev::Service<
            actix_http::Request,
            Response = ServiceResponse,
            Error = ServiceError,
        >,
{
    let resp = test::call_service(app, req).await;
    let status = resp.status().as_u16();
    let headers = resp.headers().clone();
    let body = test::read_body(resp).await;
    let value = serde_json::from_slice::<Value>(&body)
        .unwrap_or_else(|_| json!({"raw_body": String::from_utf8_lossy(&body).to_string()}));
    (status, value, headers)
}

fn publish_form(data_id: &str, content: &str) -> Value {
    json!({
        "dataId": data_id,
        "groupName": "DEFAULT_GROUP",
        "namespaceId": "public",
        "content": content
    })
}

async fn publish<S>(app: &S, form: Value) -> (u16, Value)
where
    S: actix_web::dev::Service<
            actix_http::Request,
            Response = ServiceResponse,
            Error = ServiceError,
        >,
{
    let (status, body, _) = call(
        app,
        test::TestRequest::post()
            .uri("/nacos/v3/admin/cs/config")
            .set_form(form)
            .to_request(),
    )
    .await;
    (status, body)
}

#[actix_web::test]
async fn publish_preserves_unset_type_and_blank_src_user_falls_back() {
    let ts = TestStore::open().await;
    let app = build_app(ts.store()).await;

    let mut form = publish_form("unset.yaml", "a: 1");
    form["type"] = json!("unset");
    form["srcUser"] = json!("   ");
    let (status, body) = publish(&app, form).await;
    assert_eq!(status, 200, "{body:?}");
    assert_eq!(body["code"], 0, "{body:?}");

    let (_, detail, _) = call(
        &app,
        test::TestRequest::get()
            .uri("/nacos/v3/admin/cs/config?dataId=unset.yaml&groupName=DEFAULT_GROUP&namespaceId=public")
            .to_request(),
    )
    .await;
    assert_eq!(detail["data"]["type"], "unset", "{detail:?}");
    let stored = ts
        .store()
        .config_find_one("unset.yaml", "DEFAULT_GROUP", "public")
        .await
        .unwrap()
        .expect("config stored");
    assert_eq!(stored.config_type, "unset");
    // Blank srcUser falls back to the (empty) authenticated identity and
    // upstream serializes empty optional fields as JSON null.
    assert_eq!(stored.src_user, "");
    assert!(detail["data"]["createUser"].is_null());
}

#[actix_web::test]
async fn config_tags_trailing_comma_matches_java_split() {
    let ts = TestStore::open().await;
    let app = build_app(ts.store()).await;

    let mut form = publish_form("tags.yaml", "a: 1");
    form["configTags"] = json!("t1,t2,t3,t4,t5,");
    let (status, body) = publish(&app, form).await;
    assert_eq!(
        status, 200,
        "trailing comma must not count as a 6th tag: {body:?}"
    );

    let mut too_many = publish_form("tags2.yaml", "a: 1");
    too_many["configTags"] = json!("t1,t2,t3,t4,t5,t6");
    let (status, body) = publish(&app, too_many).await;
    assert_eq!(status, 400, "{body:?}");
    assert_eq!(body["code"], 20002);
}

#[actix_web::test]
async fn publish_and_metadata_preserve_desc_when_omitted_and_clear_when_empty() {
    let ts = TestStore::open().await;
    let app = build_app(ts.store()).await;

    let mut initial = publish_form("desc.yaml", "v1");
    initial["desc"] = json!("keep me");
    initial["use"] = json!("app");
    initial["effect"] = json!("LOCAL");
    initial["schema"] = json!("v1-schema");
    initial["changeMessage"] = json!("first publish");
    let (status, body) = publish(&app, initial).await;
    assert_eq!(status, 200, "{body:?}");

    // Omitting desc on formal update must keep the existing description.
    let (status, body) = publish(&app, publish_form("desc.yaml", "v2")).await;
    assert_eq!(status, 200, "{body:?}");
    let (_, detail, _) = call(
        &app,
        test::TestRequest::get()
            .uri("/nacos/v3/admin/cs/config?dataId=desc.yaml&groupName=DEFAULT_GROUP&namespaceId=public")
            .to_request(),
    )
    .await;
    assert_eq!(detail["data"]["desc"], "keep me", "{detail:?}");

    // Metadata update with omitted desc/configTags must not clear them.
    let (status, body, _) = call(
        &app,
        test::TestRequest::put()
            .uri("/nacos/v3/admin/cs/config/metadata")
            .set_form(json!({
                "dataId": "desc.yaml",
                "groupName": "DEFAULT_GROUP",
                "namespaceId": "public"
            }))
            .to_request(),
    )
    .await;
    assert_eq!(status, 200, "{body:?}");
    let (_, detail, _) = call(
        &app,
        test::TestRequest::get()
            .uri("/nacos/v3/admin/cs/config?dataId=desc.yaml&groupName=DEFAULT_GROUP&namespaceId=public")
            .to_request(),
    )
    .await;
    assert_eq!(detail["data"]["desc"], "keep me", "{detail:?}");

    // Explicit empty desc clears it.
    let (status, body, _) = call(
        &app,
        test::TestRequest::put()
            .uri("/nacos/v3/admin/cs/config/metadata")
            .set_form(json!({
                "dataId": "desc.yaml",
                "groupName": "DEFAULT_GROUP",
                "namespaceId": "public",
                "desc": ""
            }))
            .to_request(),
    )
    .await;
    assert_eq!(status, 200, "{body:?}");
    let (_, detail, _) = call(
        &app,
        test::TestRequest::get()
            .uri("/nacos/v3/admin/cs/config?dataId=desc.yaml&groupName=DEFAULT_GROUP&namespaceId=public")
            .to_request(),
    )
    .await;
    assert!(detail["data"]["desc"].is_null(), "{detail:?}");

    // Missing config returns HTTP 404 with code 500 (upstream NOT_FOUND).
    let (status, body, _) = call(
        &app,
        test::TestRequest::put()
            .uri("/nacos/v3/admin/cs/config/metadata")
            .set_form(json!({
                "dataId": "missing.yaml",
                "groupName": "DEFAULT_GROUP",
                "namespaceId": "public",
                "desc": "x"
            }))
            .to_request(),
    )
    .await;
    assert_eq!(status, 404, "{body:?}");
    assert_eq!(body["code"], 30000);
}

#[actix_web::test]
async fn history_detail_uses_upstream_ext_info_keys_and_null_change_message() {
    let ts = TestStore::open().await;
    let app = build_app(ts.store()).await;

    let mut form = publish_form("history.yaml", "v1");
    form["desc"] = json!("history desc");
    form["use"] = json!("history use");
    form["schema"] = json!("v1-schema");
    form["changeMessage"] = json!("fix auth");
    let (status, body) = publish(&app, form).await;
    assert_eq!(status, 200, "{body:?}");

    let (_, list, _) = call(
        &app,
        test::TestRequest::get()
            .uri("/nacos/v3/admin/cs/history/list?dataId=history.yaml&groupName=DEFAULT_GROUP&namespaceId=public")
            .to_request(),
    )
    .await;
    assert_eq!(list["code"], 0, "{list:?}");
    let nid = list["data"]["pageItems"][0]["id"].as_str().unwrap();
    let (_, detail, _) = call(
        &app,
        test::TestRequest::get()
            .uri(&format!(
                "/nacos/v3/admin/cs/history?dataId=history.yaml&groupName=DEFAULT_GROUP&namespaceId=public&nid={nid}"
            ))
            .to_request(),
    )
    .await;
    assert_eq!(detail["code"], 0, "{detail:?}");
    let first = &detail["data"];
    assert_eq!(first["changeMessage"], "fix auth", "{detail:?}");
    assert_eq!(first["schema"], "v1-schema", "{detail:?}");
    let ext: Value = serde_json::from_str(first["extInfo"].as_str().unwrap()).unwrap();
    assert_eq!(ext["c_desc"], "history desc", "{ext:?}");
    assert_eq!(ext["c_use"], "history use", "{ext:?}");
    assert_eq!(ext["c_schema"], "v1-schema", "{ext:?}");
    assert!(ext.get("desc").is_none(), "{ext:?}");
    assert!(ext.get("schema").is_none(), "{ext:?}");
    assert_eq!(ext["change_message"], "fix auth", "{ext:?}");

    // A publish without changeMessage emits an explicit JSON null.
    let (status, body) = publish(&app, publish_form("history.yaml", "v2")).await;
    assert_eq!(status, 200, "{body:?}");
    let (_, list, _) = call(
        &app,
        test::TestRequest::get()
            .uri("/nacos/v3/admin/cs/history/list?dataId=history.yaml&groupName=DEFAULT_GROUP&namespaceId=public")
            .to_request(),
    )
    .await;
    let nid = list["data"]["pageItems"][0]["id"].as_str().unwrap();
    let (_, detail, _) = call(
        &app,
        test::TestRequest::get()
            .uri(&format!(
                "/nacos/v3/admin/cs/history?dataId=history.yaml&groupName=DEFAULT_GROUP&namespaceId=public&nid={nid}"
            ))
            .to_request(),
    )
    .await;
    let first = &detail["data"];
    assert!(
        first.get("changeMessage").is_some_and(|v| v.is_null()),
        "{detail:?}"
    );
}

#[actix_web::test]
async fn accurate_search_uses_exact_equality() {
    let ts = TestStore::open().await;
    let app = build_app(ts.store()).await;

    for data_id in ["app.yaml", "app-extra.yaml"] {
        let (status, body) = publish(&app, publish_form(data_id, "k: v")).await;
        assert_eq!(status, 200, "{body:?}");
    }

    let (_, blur, _) = call(
        &app,
        test::TestRequest::get()
            .uri("/nacos/v3/admin/cs/config/list?dataId=*app*&search=blur")
            .to_request(),
    )
    .await;
    assert_eq!(blur["data"]["totalCount"], 2, "{blur:?}");

    let (_, exact, _) = call(
        &app,
        test::TestRequest::get()
            .uri("/nacos/v3/admin/cs/config/list?dataId=app.yaml&search=accurate")
            .to_request(),
    )
    .await;
    assert_eq!(exact["data"]["totalCount"], 1, "{exact:?}");
    assert_eq!(exact["data"]["pageItems"][0]["dataId"], "app.yaml");
}

#[actix_web::test]
async fn gray_query_sets_content_type_for_v3_client() {
    let ts = TestStore::open().await;
    let app = build_app(ts.store()).await;

    let (status, body) = publish(&app, publish_form("gray-type.yaml", "formal")).await;
    assert_eq!(status, 200, "{body:?}");

    let (status, body, _) = call(
        &app,
        test::TestRequest::post()
            .uri("/nacos/v3/admin/cs/config")
            .insert_header(("betaIps", "127.0.0.1"))
            .set_form(json!({
                "dataId": "gray-type.yaml",
                "groupName": "DEFAULT_GROUP",
                "namespaceId": "public",
                "content": "beta"
            }))
            .to_request(),
    )
    .await;
    assert_eq!(status, 200, "{body:?}");

    let (_, client, _) = call(
        &app,
        test::TestRequest::get()
            .uri("/nacos/v3/client/cs/config?dataId=gray-type.yaml&groupName=DEFAULT_GROUP&namespaceId=public")
            .insert_header(("ClientIp", "127.0.0.1"))
            .to_request(),
    )
    .await;
    assert_eq!(client["data"]["content"], "beta", "{client:?}");
    assert_eq!(client["data"]["beta"], true, "{client:?}");
    assert_eq!(client["data"]["contentType"], "text", "{client:?}");
}

#[actix_web::test]
async fn export_header_and_batch_delete_repeated_ids_match_upstream() {
    let ts = TestStore::open().await;
    let app = build_app(ts.store()).await;

    let (status, body) = publish(&app, publish_form("del-1.yaml", "v1")).await;
    assert_eq!(status, 200, "{body:?}");
    let (status, body) = publish(&app, publish_form("del-2.yaml", "v1")).await;
    assert_eq!(status, 200, "{body:?}");

    let (_, detail1, _) = call(
        &app,
        test::TestRequest::get()
            .uri("/nacos/v3/admin/cs/config?dataId=del-1.yaml&groupName=DEFAULT_GROUP")
            .to_request(),
    )
    .await;
    let (_, detail2, _) = call(
        &app,
        test::TestRequest::get()
            .uri("/nacos/v3/admin/cs/config?dataId=del-2.yaml&groupName=DEFAULT_GROUP")
            .to_request(),
    )
    .await;
    let id1 = detail1["data"]["id"].as_str().unwrap();
    let id2 = detail2["data"]["id"].as_str().unwrap();
    assert_ne!(id1, "0", "upstream numeric config id must be assigned");
    assert_ne!(id2, "0", "upstream numeric config id must be assigned");
    assert_ne!(id1, id2, "each config must receive a distinct numeric id");

    let (status, _, headers) = call(
        &app,
        test::TestRequest::get()
            .uri("/nacos/v3/admin/cs/config/export?namespaceId=public")
            .to_request(),
    )
    .await;
    assert_eq!(status, 200);
    let disposition = headers
        .get("content-disposition")
        .unwrap()
        .to_str()
        .unwrap();
    assert!(
        disposition.starts_with("attachment;filename=nacos_config_export_")
            && !disposition.contains('"'),
        "{disposition}"
    );

    // Wrong namespace skips both ids.
    let (status, body, _) = call(
        &app,
        test::TestRequest::delete()
            .uri(&format!(
                "/nacos/v3/admin/cs/config/batch?ids={id1}&ids={id2}&namespaceId=other"
            ))
            .to_request(),
    )
    .await;
    assert_eq!(status, 200, "{body:?}");
    assert!(
        ts.store()
            .config_find_one("del-1.yaml", "DEFAULT_GROUP", "public")
            .await
            .unwrap()
            .is_some()
    );

    // Repeated ids in the right namespace delete both rows on SQL and
    // RocksDB-backed stores.
    let (status, body, _) = call(
        &app,
        test::TestRequest::delete()
            .uri(&format!(
                "/nacos/v3/admin/cs/config/batch?ids={id1}&ids={id2}&namespaceId=public"
            ))
            .to_request(),
    )
    .await;
    assert_eq!(status, 200, "{body:?}");
    assert!(
        ts.store()
            .config_find_one("del-1.yaml", "DEFAULT_GROUP", "public")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        ts.store()
            .config_find_one("del-2.yaml", "DEFAULT_GROUP", "public")
            .await
            .unwrap()
            .is_none()
    );
}

#[actix_web::test]
async fn clone_supports_source_namespace_and_upstream_result_keys() {
    let ts = TestStore::open().await;
    let app = build_app(ts.store()).await;

    let (status, body) = publish(&app, publish_form("clone-src.yaml", "v1")).await;
    assert_eq!(status, 200, "{body:?}");
    let (_, detail, _) = call(
        &app,
        test::TestRequest::get()
            .uri("/nacos/v3/admin/cs/config?dataId=clone-src.yaml&groupName=DEFAULT_GROUP&namespaceId=public")
            .to_request(),
    )
    .await;
    let id = detail["data"]["id"].as_str().unwrap().to_string();
    assert_ne!(id, "0", "upstream numeric config id must be assigned");

    let (status, body, _) = call(
        &app,
        test::TestRequest::post()
            .uri("/nacos/v3/admin/cs/config/clone?namespaceId=public&sourceNamespaceId=public&policy=ABORT")
            .set_json(json!([{ "configId": id, "targetDataId": "clone-dst.yaml" }]))
            .to_request(),
    )
    .await;
    assert_eq!(status, 200, "{body:?}");
    assert_eq!(body["data"]["succCount"], 1, "{body:?}");
    assert!(body["data"].get("successCount").is_none(), "{body:?}");
    let copied = ts
        .store()
        .config_find_one("clone-dst.yaml", "DEFAULT_GROUP", "public")
        .await
        .unwrap();
    assert_eq!(copied.map(|c| c.content), Some("v1".to_string()));

    // Clone from a nonexistent source namespace returns HTTP 200 with
    // NAMESPACE_NOT_EXIST and `succCount: 0` (upstream ConfigCloneService).
    let (status, body, _) = call(
        &app,
        test::TestRequest::post()
            .uri("/nacos/v3/admin/cs/config/clone?namespaceId=public&sourceNamespaceId=ns-empty&policy=ABORT")
            .set_json(json!([{ "configId": id }]))
            .to_request(),
    )
    .await;
    assert_eq!(status, 200, "{body:?}");
    assert_eq!(body["code"], 22001, "{body:?}");
    assert_eq!(body["data"]["succCount"], 0, "{body:?}");
}

#[actix_web::test]
async fn clone_empty_selection_preserves_upstream_business_failure() {
    let ts = TestStore::open().await;
    let app = build_app(ts.store()).await;

    // Upstream ConfigCloneService and 3.3.2's cloneConfigWithResult expect
    // HTTP 200 + NO_SELECTED_CONFIG (100006) + data.succCount = 0. An HTTP 400
    // with a string data body makes the official maintainer SDK throw instead
    // of returning the business Result.
    let (status, body, _) = call(
        &app,
        test::TestRequest::post()
            .uri("/nacos/v3/admin/cs/config/clone?namespaceId=public&sourceNamespaceId=public&policy=ABORT")
            .set_json(json!([]))
            .to_request(),
    )
    .await;
    assert_eq!(status, 200, "{body:?}");
    assert_eq!(body["code"], 100006, "{body:?}");
    assert_eq!(body["message"], "No configuration selected", "{body:?}");
    assert_eq!(body["data"]["succCount"], 0, "{body:?}");
}

#[actix_web::test]
async fn upstream_config_listener_route_is_registered() {
    let ts = TestStore::open().await;
    let app = build_app(ts.store()).await;

    let (status, body, _) = call(
        &app,
        test::TestRequest::get()
            .uri("/nacos/v3/admin/cs/config/listener?dataId=not-there.yaml&groupName=DEFAULT_GROUP")
            .to_request(),
    )
    .await;
    assert_eq!(status, 200, "{body:?}");
    assert_eq!(body["data"]["queryType"], "config", "{body:?}");
}

/// Upstream `RequestUtil.getSrcUserName` / `WebUtils.getRemoteIp`: with auth
/// disabled, `username` form parameter and `X-Real-IP` header must populate
/// `createUser` / `createIp` / history `srcUser` / `srcIp`; the "U" history
/// row must carry the pre-update `extInfo` metadata.
#[actix_web::test]
async fn publish_resolves_x_real_ip_and_username_fallback() {
    let ts = TestStore::open().await;
    let app = build_app(ts.store()).await;
    let mut form = publish_form("identity-test.yaml", "v1");
    form["username"] = json!("sdkdiff-state-probe");
    form["desc"] = json!("old desc");
    form["configTags"] = json!("tag-alpha");

    let (status, body, _) = call(
        &app,
        test::TestRequest::post()
            .uri("/nacos/v3/admin/cs/config")
            .insert_header(("X-Real-IP", "203.0.113.9"))
            .set_form(form.clone())
            .to_request(),
    )
    .await;
    assert_eq!(status, 200, "{body:?}");
    assert_eq!(body["data"], true, "{body:?}");

    let (_, detail, _) = call(
        &app,
        test::TestRequest::get()
            .uri("/nacos/v3/admin/cs/config?dataId=identity-test.yaml&groupName=DEFAULT_GROUP&namespaceId=public")
            .to_request(),
    )
    .await;
    assert_eq!(detail["data"]["createIp"], "203.0.113.9", "{detail:?}");
    assert_eq!(
        detail["data"]["createUser"], "sdkdiff-state-probe",
        "{detail:?}"
    );
    assert_eq!(
        detail["data"]["encryptedDataKey"], "",
        "upstream emits empty encryptedDataKey when encryption is off: {detail:?}"
    );

    form["content"] = json!("v2");
    form["desc"] = json!("new desc");
    form["configTags"] = json!("tag-beta");
    let (status, body, _) = call(
        &app,
        test::TestRequest::post()
            .uri("/nacos/v3/admin/cs/config")
            .insert_header(("X-Real-IP", "203.0.113.9"))
            .set_form(form)
            .to_request(),
    )
    .await;
    assert_eq!(status, 200, "{body:?}");

    let (_, history, _) = call(
        &app,
        test::TestRequest::get()
            .uri("/nacos/v3/admin/cs/history/list?dataId=identity-test.yaml&groupName=DEFAULT_GROUP&namespaceId=public")
            .to_request(),
    )
    .await;
    let items = history["data"]["pageItems"]
        .as_array()
        .unwrap_or_else(|| panic!("history pageItems missing: {history:?}"));
    assert_eq!(items.len(), 2, "{history:?}");
    let update = items
        .iter()
        .find(|item| item["opType"] == "U")
        .expect("update history row");
    assert_eq!(update["srcIp"], "203.0.113.9", "{update:?}");
    assert_eq!(update["srcUser"], "sdkdiff-state-probe", "{update:?}");
    assert!(
        update["md5"].is_null(),
        "upstream history list mapper omits md5: {update:?}"
    );
    let nid = update["id"]
        .as_str()
        .unwrap_or_else(|| panic!("history id missing: {update:?}"));
    let (_, detail, _) = call(
        &app,
        test::TestRequest::get()
            .uri(&format!(
                "/nacos/v3/admin/cs/history?dataId=identity-test.yaml&groupName=DEFAULT_GROUP&namespaceId=public&nid={nid}"
            ))
            .to_request(),
    )
    .await;
    assert!(
        detail["data"]["md5"].is_string(),
        "upstream history detail mapper populates md5: {detail:?}"
    );
    let ext: Value = serde_json::from_str(detail["data"]["extInfo"].as_str().unwrap()).unwrap();
    assert_eq!(ext["c_desc"], "old desc", "{ext:?}");
    assert_eq!(ext["config_tags"], "tag-alpha", "{ext:?}");
}
