mod common;

use batata_plugin_apollo::api::dto::{AppDTO, AppNamespaceDTO, ClusterDTO, ItemDTO, NamespaceDTO};
use batata_plugin_apollo::persistence::traits::{
    AppNamespacePersistence, CommitPersistence, NamespacePersistence, ReleaseHistoryPersistence,
};
use batata_plugin_apollo::service::{
    AppNamespaceService, AppService, ClusterService, CommitService, ItemService, NamespaceService,
    ReleaseService,
};
use serde_json::json;

fn item(key: &str, value: &str, operator: &str) -> ItemDTO {
    ItemDTO {
        id: None,
        namespace_id: None,
        key: key.into(),
        value: value.into(),
        r#type: Some(0),
        comment: None,
        line_num: None,
        data_change_created_by: Some(operator.into()),
        data_change_last_modified_by: None,
        data_change_created_time: None,
        data_change_last_time: None,
    }
}

#[tokio::test]
async fn cluster_creation_instantiates_app_namespaces_and_audit_users() {
    let p = common::make_embedded_persistence().await;
    let app = AppService::new(p.clone())
        .create(AppDTO {
            app_id: "state-app".into(),
            name: "State App".into(),
            org_id: "org".into(),
            org_name: "Org".into(),
            owner_name: "tester".into(),
            owner_email: "t@example.com".into(),
            data_change_created_by: Some("tester".into()),
            data_change_last_modified_by: None,
            data_change_created_time: None,
            data_change_last_time: None,
        })
        .await
        .expect("create app");
    assert_eq!(app.data_change_last_modified_by.as_deref(), Some("tester"));

    let app_ns = AppNamespaceService::new(p.clone())
        .create(AppNamespaceDTO {
            id: None,
            name: "custom-ns".into(),
            app_id: "state-app".into(),
            format: "properties".into(),
            is_public: false,
            comment: String::new(),
            data_change_created_by: Some("tester".into()),
            data_change_last_modified_by: None,
            data_change_created_time: None,
            data_change_last_time: None,
        })
        .await
        .expect("create app namespace");
    assert_eq!(
        app_ns.data_change_last_modified_by.as_deref(),
        Some("tester")
    );
    let stored_app_ns = AppNamespacePersistence::get_app_namespace(&p, "state-app", "custom-ns")
        .await
        .expect("load app namespace")
        .expect("app namespace row");
    assert_eq!(
        stored_app_ns.data_change_last_modified_by.as_deref(),
        Some("tester")
    );

    let cluster = ClusterService::new(p.clone())
        .create(
            "state-app",
            ClusterDTO {
                name: "state-cluster".into(),
                app_id: "state-app".into(),
                parent_cluster_id: None,
                comment: None,
                data_change_created_by: Some("tester".into()),
                data_change_last_modified_by: None,
                data_change_created_time: None,
                data_change_last_time: None,
            },
        )
        .await
        .expect("create cluster");
    assert_eq!(
        cluster.data_change_last_modified_by.as_deref(),
        Some("tester")
    );

    // Upstream `ClusterController.create` with autoCreatePrivateNamespace=true
    // instantiates every AppNamespace of the app inside the new cluster.
    let ns_svc = NamespaceService::new(p.clone());
    for name in ["application", "custom-ns"] {
        let ns = ns_svc
            .get("state-app", "state-cluster", name)
            .await
            .expect("load namespace")
            .unwrap_or_else(|| panic!("namespace {name} must be instantiated"));
        assert_eq!(ns.data_change_last_modified_by.as_deref(), Some("tester"));
        let wire = serde_json::to_value(&ns).unwrap();
        assert!(
            !wire.as_object().unwrap().contains_key("format"),
            "upstream NamespaceDTO has no format"
        );
        assert!(
            !wire.as_object().unwrap().contains_key("isPublic"),
            "upstream NamespaceDTO has no isPublic"
        );
        assert!(
            !wire.as_object().unwrap().contains_key("comment"),
            "upstream NamespaceDTO has no comment"
        );
    }
}

#[tokio::test]
async fn item_writes_persist_upstream_commits_and_deletes() {
    let p = common::make_embedded_persistence().await;
    let app_svc = AppService::new(p.clone());
    let app = app_svc
        .create(AppDTO {
            app_id: "commit-app".into(),
            name: "Commit App".into(),
            org_id: "org".into(),
            org_name: "Org".into(),
            owner_name: "tester".into(),
            owner_email: "t@example.com".into(),
            data_change_created_by: Some("tester".into()),
            data_change_last_modified_by: None,
            data_change_created_time: None,
            data_change_last_time: None,
        })
        .await
        .expect("create app");
    assert_eq!(app.data_change_last_modified_by.as_deref(), Some("tester"));

    let ns = NamespaceService::new(p.clone())
        .create(
            "commit-app",
            "default",
            NamespaceDTO {
                app_id: "commit-app".into(),
                cluster_name: "default".into(),
                namespace_name: "items-ns".into(),
                format: Some("properties".into()),
                is_public: Some(false),
                comment: None,
                data_change_created_by: Some("tester".into()),
                data_change_last_modified_by: None,
                data_change_created_time: None,
                data_change_last_time: None,
            },
        )
        .await
        .expect("create namespace");
    assert_eq!(ns.data_change_last_modified_by.as_deref(), Some("tester"));

    let items = ItemService::new(p.clone());
    let k1 = items
        .create(
            "commit-app",
            "default",
            "items-ns",
            item("k1", "v1", "tester"),
        )
        .await
        .expect("create k1");
    assert!(k1.namespace_id.is_some(), "ItemDTO must carry namespaceId");
    assert_eq!(k1.data_change_last_modified_by.as_deref(), Some("tester"));
    items
        .create(
            "commit-app",
            "default",
            "items-ns",
            item("k2", "v2", "tester"),
        )
        .await
        .expect("create k2");
    items
        .create(
            "commit-app",
            "default",
            "items-ns",
            item("k3", "v3", "tester"),
        )
        .await
        .expect("create k3");

    let mut update = item("k1", "v1-updated", "tester");
    update.data_change_last_modified_by = Some("tester".into());
    items
        .update("commit-app", "default", "items-ns", k1.id.unwrap(), update)
        .await
        .expect("update k1");
    items
        .delete_by_key("commit-app", "default", "items-ns", "k3", "tester")
        .await
        .expect("delete k3");

    // Upstream `ItemController` writes one commit per create/update/delete.
    let commits = CommitService::new(p.clone())
        .list("commit-app", "default", "items-ns")
        .await
        .expect("list commits");
    assert_eq!(commits.len(), 5, "3 creates + 1 update + 1 delete");
    for commit in &commits {
        assert_eq!(commit.data_change_created_by.as_deref(), Some("tester"));
        assert_eq!(
            commit.data_change_last_modified_by.as_deref(),
            Some("tester")
        );
        let body: serde_json::Value = serde_json::from_str(&commit.change_sets).unwrap();
        assert!(body.get("createItems").is_some());
        assert!(body.get("updateItems").is_some());
        assert!(body.get("deleteItems").is_some());
    }
    assert!(
        commits.iter().any(
            |c| serde_json::from_str::<serde_json::Value>(&c.change_sets).unwrap()["updateItems"]
                [0]["oldItem"]["value"]
                == json!("v1")
        ),
        "update commit must persist the old/new item pair"
    );
    // Upstream persists changeSets with Gson: isDeleted/deletedAt are present
    // and Date fields use "yyyy-MM-dd HH:mm:ss", unlike Jackson /items.
    let delete_commit = commits
        .iter()
        .find(|c| {
            serde_json::from_str::<serde_json::Value>(&c.change_sets).unwrap()["deleteItems"]
                .as_array()
                .is_some_and(|a| !a.is_empty())
        })
        .expect("delete commit");
    let gson: serde_json::Value = serde_json::from_str(&delete_commit.change_sets).unwrap();
    let deleted_snapshot = &gson["deleteItems"][0];
    assert_eq!(deleted_snapshot["isDeleted"], json!(true));
    assert!(deleted_snapshot["deletedAt"].as_i64().unwrap() > 0);
    let created_time = deleted_snapshot["dataChangeCreatedTime"].as_str().unwrap();
    assert!(
        created_time.contains(' ') && !created_time.contains('T'),
        "Gson date format must be yyyy-MM-dd HH:mm:ss, got {created_time}"
    );

    let deleted = items
        .list_deleted_since_last_release("commit-app", "default", "items-ns")
        .await
        .expect("list deleted items");
    assert_eq!(
        deleted.len(),
        1,
        "deleted item comes from commit changeSets"
    );
    assert_eq!(deleted[0].key, "k3");
    let stored_ns =
        NamespacePersistence::get_by_app_cluster(&p, "commit-app", "default", "items-ns")
            .await
            .expect("load stored namespace")
            .expect("namespace row");
    assert_eq!(deleted[0].namespace_id, Some(stored_ns.id));
}

#[tokio::test]
async fn release_publish_aligns_history_and_audit_fields() {
    let p = common::make_embedded_persistence().await;
    let app = AppService::new(p.clone())
        .create(AppDTO {
            app_id: "release-app".into(),
            name: "Release App".into(),
            org_id: "org".into(),
            org_name: "Org".into(),
            owner_name: "tester".into(),
            owner_email: "t@example.com".into(),
            data_change_created_by: Some("tester".into()),
            data_change_last_modified_by: None,
            data_change_created_time: None,
            data_change_last_time: None,
        })
        .await
        .expect("create app");
    assert_eq!(app.data_change_last_modified_by.as_deref(), Some("tester"));

    let release_svc = ReleaseService::new(p.clone());
    let r1 = release_svc
        .publish(
            "release-app",
            "default",
            "application",
            "r1",
            Some("first".into()),
            "tester",
            false,
        )
        .await
        .expect("publish r1");
    assert_eq!(r1.data_change_created_by.as_deref(), Some("tester"));
    assert_eq!(r1.data_change_last_modified_by.as_deref(), Some("tester"));
    let wire = serde_json::to_value(&r1).unwrap();
    assert!(
        !wire.as_object().unwrap().contains_key("releaseId"),
        "upstream ReleaseDTO has no releaseId"
    );
    assert_eq!(wire["dataChangeLastModifiedBy"], json!("tester"));

    let r2 = release_svc
        .publish(
            "release-app",
            "default",
            "application",
            "r2",
            Some("second".into()),
            "tester",
            true,
        )
        .await
        .expect("publish r2");

    let (active, total) = release_svc
        .find_active_releases("release-app", "default", "application", 0, 10)
        .await
        .expect("active releases");
    assert_eq!(total, 2);
    assert_eq!(active.len(), 2, "upstream /releases/active returns a list");
    assert_eq!(active[0].name, "r2");
    assert_eq!(active[1].name, "r1");

    let (histories, history_total) = release_svc
        .find_release_history("release-app", "default", "application", 0, 10)
        .await
        .expect("release histories");
    assert_eq!(history_total, 2);
    assert_eq!(histories.len(), 2);
    assert_eq!(
        histories[0].branch_name, "default",
        "branchName is clusterName"
    );
    assert_eq!(histories[0].release_id, r2.id.unwrap());
    assert_eq!(histories[0].previous_release_id, r1.id.unwrap());
    assert_eq!(
        histories[0].operation_context["isEmergencyPublish"],
        json!(true)
    );
    assert_eq!(
        histories[0].data_change_last_modified_by.as_deref(),
        Some("tester")
    );
    assert_eq!(histories[1].previous_release_id, 0);
    assert_eq!(
        histories[1].operation_context["isEmergencyPublish"],
        json!(false)
    );

    let (release_rows, _) = release_svc
        .find_active_releases("release-app", "default", "application", 1, 1)
        .await
        .expect("paged active releases");
    assert_eq!(release_rows.len(), 1, "page/size must be applied");
    assert_eq!(release_rows[0].name, "r1");

    // Commit audit fields are also stored for release histories.
    let models = ReleaseHistoryPersistence::find_release_history(
        &p,
        "release-app",
        "default",
        "application",
        0,
        10,
    )
    .await
    .expect("history rows")
    .0;
    assert_eq!(models.len(), 2);
    assert_eq!(
        models[0].data_change_last_modified_by.as_deref(),
        Some("tester")
    );

    // CommitPersistence list remains ordered newest-first for /commit.
    let commits = CommitPersistence::list_by_namespace(&p, "release-app", "default", "application")
        .await
        .expect("commit rows");
    assert_eq!(commits.len(), 0, "publish alone creates no item commits");
}

#[actix_web::test]
async fn upstream_empty_histories_and_sorted_release_configurations() {
    use actix_web::{App, test, web};
    use batata_plugin_apollo::persistence::traits::ApolloPersistenceService;

    let p: std::sync::Arc<dyn ApolloPersistenceService> = common::make_embedded_persistence().await;
    AppService::new(p.clone())
        .create(AppDTO {
            app_id: "wire-app".into(),
            name: "Wire App".into(),
            org_id: "org".into(),
            org_name: "Org".into(),
            owner_name: "tester".into(),
            owner_email: "t@example.com".into(),
            data_change_created_by: Some("tester".into()),
            data_change_last_modified_by: None,
            data_change_created_time: None,
            data_change_last_time: None,
        })
        .await
        .expect("create app");

    let svc = test::init_service(
        App::new()
            .app_data(web::Data::new(p.clone()))
            .configure(batata_plugin_apollo::route::configure_routes),
    )
    .await;

    let ns_path = "/apps/wire-app/clusters/default/namespaces/application";
    let req = test::TestRequest::get()
        .uri(&format!("{ns_path}/releases/histories"))
        .to_request();
    let resp = test::call_service(&svc, req).await;
    assert_eq!(resp.status(), 200);
    assert!(
        test::read_body(resp).await.is_empty(),
        "upstream returns an empty 200 body for a namespace with no release history"
    );

    let item_svc = ItemService::new(p.clone());
    for (key, value) in [("z.last", "3"), ("a.first", "1"), ("m.middle", "2")] {
        item_svc
            .create(
                "wire-app",
                "default",
                "application",
                item(key, value, "tester"),
            )
            .await
            .expect("create item");
    }
    ReleaseService::new(p.clone())
        .publish(
            "wire-app",
            "default",
            "application",
            "r1",
            Some("first".into()),
            "tester",
            false,
        )
        .await
        .expect("publish r1");

    let req = test::TestRequest::get()
        .uri(&format!("{ns_path}/releases/all"))
        .to_request();
    let releases: serde_json::Value = test::call_and_read_body_json(&svc, req).await;
    let configurations = releases[0]["configurations"].as_str().unwrap();
    assert_eq!(
        configurations, r#"{"a.first":"1","m.middle":"2","z.last":"3"}"#,
        "upstream persists configurations in deterministic key order"
    );

    let req = test::TestRequest::get()
        .uri(&format!("{ns_path}/releases/histories"))
        .to_request();
    let histories: serde_json::Value = test::call_and_read_body_json(&svc, req).await;
    assert_eq!(histories["total"], json!(1));
    assert_eq!(histories["content"][0]["branchName"], json!("default"));
}
