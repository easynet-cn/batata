//! Upstream Apollo portal config import/export HTTP handlers.
//!
//! Registered additively alongside batata's JSON `ConfigImportDTO` routes:
//! - `POST /configs/import` and `POST /openapi/v1/configs/import` dispatch
//!   `multipart/form-data` to the upstream ZIP importer, keeping JSON on the
//!   existing handler for `batata-ui`.
//! - `GET /configs/export` and `GET /openapi/v1/configs/export` emit upstream
//!   ZIP archives.
//! - `/apps/{appId}/envs/{env}/clusters/{cluster}/namespaces/{ns}/items/import|export`
//!   implement the upstream legacy single-namespace file endpoints.

use std::sync::Arc;

use actix_multipart::Multipart;
use actix_web::guard::GuardContext;
use actix_web::http::header::{CONTENT_DISPOSITION, CONTENT_TYPE};
use actix_web::{HttpRequest, HttpResponse, Responder, web};
use futures::StreamExt;

use crate::api::dto::{ErrorResponse, ItemChangeSets};
use crate::persistence::traits::{ApolloPersistenceService, NamespacePersistence};
use crate::service::app_service::AppService;
use crate::service::config_zip_service::{
    apply_import_zip, build_export_zip, export_filename, export_namespace_content,
    parse_config_items, parse_conflict_action, parse_envs, parse_import_zip,
};
use crate::service::item_service::ItemService;
use crate::service::item_set_service::ItemSetService;
use crate::service::namespace_service::NamespaceService;

/// Route guard distinguishing upstream multipart uploads from batata's JSON body.
pub(crate) fn is_multipart(ctx: &GuardContext<'_>) -> bool {
    ctx.head()
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("multipart/form-data"))
}

fn query_param(req: &HttpRequest, key: &str) -> Option<String> {
    req.query_string().split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (k == key).then(|| v.to_string())
    })
}

fn bad_request(message: String) -> HttpResponse {
    HttpResponse::BadRequest().json(ErrorResponse {
        status: 400,
        message,
    })
}

/// `POST /configs/import` and `/openapi/v1/configs/import` with `multipart/form-data`.
pub async fn import_zip(
    req: HttpRequest,
    data: web::Data<Arc<dyn ApolloPersistenceService>>,
    mut payload: Multipart,
) -> impl Responder {
    let mut envs = parse_envs(query_param(&req, "envs").as_deref());
    let mut conflict = query_param(&req, "conflictAction");
    let mut zip_bytes: Option<Vec<u8>> = None;

    while let Some(Ok(mut field)) = payload.next().await {
        let field_name = field
            .content_disposition()
            .and_then(|cd| cd.get_name().map(str::to_string))
            .unwrap_or_default();
        let mut buf = Vec::new();
        while let Some(chunk) = field.next().await {
            match chunk {
                Ok(bytes) => buf.extend_from_slice(&bytes),
                Err(e) => return bad_request(format!("Failed to read multipart field: {}", e)),
            }
        }
        match field_name.as_str() {
            "envs" => {
                let text = String::from_utf8_lossy(&buf);
                let parsed = parse_envs(Some(&text));
                if !parsed.is_empty() {
                    envs = parsed;
                }
            }
            "conflictAction" => {
                conflict = Some(String::from_utf8_lossy(&buf).to_string());
            }
            "file" => zip_bytes = Some(buf),
            _ => {}
        }
    }

    let ignore_conflict_namespace = match parse_conflict_action(conflict.as_deref()) {
        Ok(ignore) => ignore,
        Err(e) => return bad_request(e.to_string()),
    };
    let Some(bytes) = zip_bytes else {
        return bad_request("Missing multipart file field".to_string());
    };
    let entries = match parse_import_zip(&bytes, &envs) {
        Ok(entries) => entries,
        Err(e) => return bad_request(e.to_string()),
    };
    match apply_import_zip(
        data.get_ref().clone(),
        entries,
        ignore_conflict_namespace,
        "admin",
    )
    .await
    {
        Ok(_) => HttpResponse::Ok().finish(),
        Err(e) => bad_request(format!("Import configs failed: {}", e)),
    }
}

/// `GET /configs/export` and `GET /openapi/v1/configs/export` (upstream ZIP).
pub async fn export_zip(
    req: HttpRequest,
    data: web::Data<Arc<dyn ApolloPersistenceService>>,
) -> impl Responder {
    let envs = parse_envs(query_param(&req, "envs").as_deref());
    let env = envs.first().cloned().unwrap_or_else(|| "DEV".to_string());
    let app_service = AppService::new(data.get_ref().clone());
    let apps = match app_service.list().await {
        Ok(apps) => apps,
        Err(e) => return HttpResponse::InternalServerError().body(e.to_string()),
    };
    let all_namespaces = match <dyn NamespacePersistence>::list_all(data.get_ref().as_ref()).await {
        Ok(namespaces) => namespaces,
        Err(e) => return HttpResponse::InternalServerError().body(e.to_string()),
    };
    let item_service = ItemService::new(data.get_ref().clone());
    let mut exported = Vec::new();
    for namespace in all_namespaces {
        let Some(app) = apps.iter().find(|a| a.app_id == namespace.app_id) else {
            continue;
        };
        let items = match item_service
            .list(
                &namespace.app_id,
                &namespace.cluster_name,
                &namespace.namespace_name,
            )
            .await
        {
            Ok(items) => items,
            Err(e) => return HttpResponse::InternalServerError().body(e.to_string()),
        };
        exported.push((
            app.clone(),
            namespace.cluster_name,
            namespace.namespace_name,
            items,
        ));
    }
    match build_export_zip(&apps, &env, &exported) {
        Ok(zip) => HttpResponse::Ok()
            .insert_header((CONTENT_TYPE, "application/zip"))
            .insert_header((
                CONTENT_DISPOSITION,
                format!(
                    "attachment;filename=apollo_config_export_{}.zip",
                    crate::service::config_zip_service::export_timestamp()
                ),
            ))
            .body(zip),
        Err(e) => HttpResponse::InternalServerError().body(e.to_string()),
    }
}

/// Legacy `GET /apps/{appId}/envs/{env}/clusters/{cluster}/namespaces/{ns}/items/export`.
pub async fn export_items_legacy(
    data: web::Data<Arc<dyn ApolloPersistenceService>>,
    path: web::Path<(String, String, String, String)>,
) -> impl Responder {
    let (app_id, _env, cluster_name, namespace_name) = path.into_inner();
    let format = <dyn NamespacePersistence>::get_by_app_cluster(
        data.get_ref().as_ref(),
        &app_id,
        &cluster_name,
        &namespace_name,
    )
    .await
    .ok()
    .flatten()
    .map(|ns| ns.format)
    .unwrap_or_else(|| "properties".to_string());
    match ItemService::new(data.get_ref().clone())
        .list(&app_id, &cluster_name, &namespace_name)
        .await
    {
        Ok(items) => HttpResponse::Ok()
            .insert_header((
                CONTENT_DISPOSITION,
                format!("attachment;filename={}", export_filename(&namespace_name)),
            ))
            .content_type("text/plain; charset=utf-8")
            .body(export_namespace_content(&items, &format)),
        Err(e) => HttpResponse::InternalServerError().body(e.to_string()),
    }
}

/// Legacy `POST /apps/{appId}/envs/{env}/clusters/{cluster}/namespaces/{ns}/items/import`.
pub async fn import_items_legacy(
    data: web::Data<Arc<dyn ApolloPersistenceService>>,
    path: web::Path<(String, String, String, String)>,
    mut payload: Multipart,
) -> impl Responder {
    let (app_id, _env, cluster_name, namespace_name) = path.into_inner();
    let mut file_bytes: Option<Vec<u8>> = None;
    while let Some(Ok(mut field)) = payload.next().await {
        let field_name = field
            .content_disposition()
            .and_then(|cd| cd.get_name().map(str::to_string))
            .unwrap_or_default();
        let mut buf = Vec::new();
        while let Some(chunk) = field.next().await {
            match chunk {
                Ok(bytes) => buf.extend_from_slice(&bytes),
                Err(e) => return bad_request(format!("Failed to read file: {}", e)),
            }
        }
        if field_name == "file" {
            file_bytes = Some(buf);
        }
    }
    let Some(bytes) = file_bytes else {
        return bad_request("Missing multipart file field".to_string());
    };
    let content = match String::from_utf8(bytes) {
        Ok(content) => content,
        Err(e) => return bad_request(format!("Invalid UTF-8 content: {}", e)),
    };
    let items = match parse_config_items(&content) {
        Ok(items) => items,
        Err(e) => return bad_request(e.to_string()),
    };
    let namespace_service = NamespaceService::new(data.get_ref().clone());
    if namespace_service
        .get(&app_id, &cluster_name, &namespace_name)
        .await
        .ok()
        .flatten()
        .is_none()
        && let Err(e) = namespace_service
            .create(
                &app_id,
                &cluster_name,
                crate::api::dto::NamespaceDTO {
                    namespace_name: namespace_name.clone(),
                    data_change_created_by: Some("admin".to_string()),
                    ..Default::default()
                },
            )
            .await
    {
        return bad_request(e.to_string());
    }
    match ItemSetService::new(data.get_ref().clone())
        .update_set(
            &app_id,
            &cluster_name,
            &namespace_name,
            ItemChangeSets {
                create_items: items.clone(),
                update_items: items,
                delete_items: Vec::new(),
            },
        )
        .await
    {
        Ok(_) => HttpResponse::Ok().finish(),
        Err(e) => bad_request(e.to_string()),
    }
}
