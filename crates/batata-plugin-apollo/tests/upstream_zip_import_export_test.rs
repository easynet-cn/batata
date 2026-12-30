//! Upstream Apollo portal ZIP import/export contract route tests.

mod common;

use std::sync::Arc;

use actix_web::{App, http::header::CONTENT_DISPOSITION, test, web};
use batata_plugin_apollo::api::dto::{AppDTO, ConfigImportDTO, ItemDTO};
use batata_plugin_apollo::persistence::traits::ApolloPersistenceService;
use batata_plugin_apollo::service::AppService;
use batata_plugin_apollo::service::config_zip_service::{
    build_export_zip, export_namespace_content, parse_import_zip,
};

fn item(key: &str, value: &str) -> ItemDTO {
    ItemDTO {
        id: None,
        namespace_id: None,
        key: key.to_string(),
        value: value.to_string(),
        r#type: Some(0),
        comment: None,
        line_num: None,
        data_change_created_by: None,
        data_change_last_modified_by: None,
        data_change_created_time: None,
        data_change_last_time: None,
    }
}

fn multipart_zip_body(boundary: &str, zip: &[u8]) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"export.zip\"\r\nContent-Type: application/zip\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(zip);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    body
}

#[actix_web::test]
async fn upstream_export_zip_and_legacy_items_export_match_portal_contract() {
    let p: Arc<dyn ApolloPersistenceService> = common::make_embedded_persistence().await;
    AppService::new(p.clone())
        .create(AppDTO {
            app_id: "demo".into(),
            name: "Demo".into(),
            owner_name: "alice".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(p))
            .configure(batata_plugin_apollo::route::configure_routes),
    )
    .await;

    let create = test::TestRequest::post()
        .uri("/configs/import")
        .set_json(ConfigImportDTO {
            app_id: "demo".into(),
            cluster_name: "default".into(),
            namespace_name: "application".into(),
            items: vec![item("k", "v")],
            data_change_created_by: None,
        })
        .to_request();
    assert_eq!(test::call_service(&app, create).await.status(), 200);

    let legacy = test::TestRequest::get()
        .uri("/apps/demo/envs/DEV/clusters/default/namespaces/application/items/export")
        .to_request();
    let resp = test::call_service(&app, legacy).await;
    assert_eq!(resp.status(), 200);
    assert_eq!(
        resp.headers().get(CONTENT_DISPOSITION).unwrap(),
        "attachment;filename=application.properties"
    );
    let items: Vec<serde_json::Value> = test::read_body_json(resp).await;
    assert_eq!(items[0]["key"], "k");
    assert_eq!(items[0]["value"], "v");

    let zip_req = test::TestRequest::get()
        .uri("/configs/export?envs=DEV")
        .to_request();
    let resp = test::call_service(&app, zip_req).await;
    assert_eq!(resp.status(), 200);
    assert_eq!(
        resp.headers().get("content-type").unwrap(),
        "application/zip"
    );
    let bytes = test::read_body(resp).await.to_vec();
    let entries = parse_import_zip(&bytes, &["DEV".to_string()]).unwrap();
    assert!(
        entries
            .iter()
            .any(|e| format!("{:?}", e).contains("application")),
        "ZIP carries namespace entry"
    );
}

#[actix_web::test]
async fn upstream_multipart_zip_import_accepts_ignore_and_cover_and_rejects_uppercase() {
    let p: Arc<dyn ApolloPersistenceService> = common::make_embedded_persistence().await;
    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(p.clone()))
            .configure(batata_plugin_apollo::route::configure_routes),
    )
    .await;
    let app_dto = AppDTO {
        app_id: "zipapp".into(),
        name: "ZipApp".into(),
        owner_name: "bob".into(),
        ..Default::default()
    };
    let zip = build_export_zip(
        std::slice::from_ref(&app_dto),
        "DEV",
        &[(
            app_dto.clone(),
            "default".into(),
            "application".into(),
            vec![item("k", "v1")],
        )],
    )
    .unwrap();
    let boundary = "----batata-test-boundary";
    let req = test::TestRequest::post()
        .uri("/configs/import?envs=DEV&conflictAction=ignore")
        .insert_header((
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        ))
        .set_payload(multipart_zip_body(boundary, &zip))
        .to_request();
    assert_eq!(test::call_service(&app, req).await.status(), 200);

    let legacy = test::TestRequest::get()
        .uri("/apps/zipapp/envs/DEV/clusters/default/namespaces/application/items/export")
        .to_request();
    let resp = test::call_service(&app, legacy).await;
    assert_eq!(resp.status(), 200);
    let items: Vec<serde_json::Value> = test::read_body_json(resp).await;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["value"], "v1");

    // `ignore` must not overwrite an existing item.
    let zip_v2 = build_export_zip(
        &[AppDTO {
            app_id: "zipapp".into(),
            owner_name: "bob".into(),
            ..Default::default()
        }],
        "DEV",
        &[(
            AppDTO {
                app_id: "zipapp".into(),
                owner_name: "bob".into(),
                ..Default::default()
            },
            "default".into(),
            "application".into(),
            vec![item("k", "v2")],
        )],
    )
    .unwrap();
    let req = test::TestRequest::post()
        .uri("/configs/import?envs=DEV&conflictAction=ignore")
        .insert_header((
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        ))
        .set_payload(multipart_zip_body(boundary, &zip_v2))
        .to_request();
    assert_eq!(test::call_service(&app, req).await.status(), 200);
    let legacy = test::TestRequest::get()
        .uri("/apps/zipapp/envs/DEV/clusters/default/namespaces/application/items/export")
        .to_request();
    let items: Vec<serde_json::Value> =
        test::read_body_json(test::call_service(&app, legacy).await).await;
    assert_eq!(items[0]["value"], "v1", "ignore keeps existing value");

    // `cover` must update the existing item.
    let req = test::TestRequest::post()
        .uri("/configs/import?envs=DEV&conflictAction=cover")
        .insert_header((
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        ))
        .set_payload(multipart_zip_body(boundary, &zip_v2))
        .to_request();
    assert_eq!(test::call_service(&app, req).await.status(), 200);
    let legacy = test::TestRequest::get()
        .uri("/apps/zipapp/envs/DEV/clusters/default/namespaces/application/items/export")
        .to_request();
    let items: Vec<serde_json::Value> =
        test::read_body_json(test::call_service(&app, legacy).await).await;
    assert_eq!(items[0]["value"], "v2", "cover updates existing value");

    // Upstream rejects non-lowercase conflictAction.
    let req = test::TestRequest::post()
        .uri("/configs/import?envs=DEV&conflictAction=IGNORE")
        .insert_header((
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        ))
        .set_payload(multipart_zip_body(boundary, &zip_v2))
        .to_request();
    assert_eq!(test::call_service(&app, req).await.status(), 400);
    let exported: Vec<serde_json::Value> =
        serde_json::from_str(&export_namespace_content(&[item("a", "1")], "properties")).unwrap();
    assert_eq!(exported[0]["id"], 0);
    assert_eq!(exported[0]["namespaceId"], 0);
    assert_eq!(exported[0]["key"], "a");
}
