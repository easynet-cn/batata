//! Module `api::consul::kv` of the `batata-server` crate.
// Consul KV Store API - Local extensions
// Re-exports from batata_plugin_consul with export/import handlers that need AppState

// Re-export all types from plugin
/// Re-exported item.
pub use batata_plugin_consul::kv::*;

// Local export/import handlers that require AppState
use actix_web::{HttpRequest, HttpResponse, web};

use super::acl::{AclService, ResourceType};
use super::model::ConsulError;
use crate::{
    config::export_model::{ConsulExportRequest, ConsulImportRequest, ConsulKVExportItem},
    model::common::AppState,
};
use serde::{Deserialize, Serialize};

/// Consul-specific import summary (keeps the existing Consul wire shape).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConsulImportResult {
    success_count: u32,
    skip_count: u32,
    fail_count: u32,
    fail_data: Vec<crate::config::export_model::ImportFailItem>,
}
use batata_config::service::import as config_import;

/// Maximum number of configs allowed in a single Consul KV export.
///
/// Some persistence backends do not cap `config_find_for_export`, so guard at
/// the API boundary before serializing the whole result set into one JSON body.
const MAX_EXPORT_CONFIGS: usize = 10_000;

/// Reject an export that would serialize an unbounded result set.
fn check_export_size(count: usize) -> Result<(), String> {
    if count > MAX_EXPORT_CONFIGS {
        return Err(format!(
            "config export exceeds the maximum of {} configs; narrow the query",
            MAX_EXPORT_CONFIGS
        ));
    }
    Ok(())
}

/// GET /v1/kv/export
/// Export all configurations in Consul format
pub async fn export_kv(
    data: web::Data<AppState>,
    acl_service: web::Data<AclService>,
    req: HttpRequest,
    query: web::Query<ConsulExportRequest>,
) -> HttpResponse {
    // Check ACL authorization for key read
    let authz = acl_service
        .authorize_request(&req, ResourceType::Key, "", false)
        .await;
    if !authz.allowed {
        return HttpResponse::Forbidden().json(ConsulError::new(&authz.reason));
    }

    let namespace_id = query
        .namespace_id
        .clone()
        .unwrap_or_else(|| "public".to_string());

    // Find configs for export using persistence
    let persistence = data.persistence();
    let storage_configs = match persistence
        .config_find_for_export(&namespace_id, None, None, None)
        .await
    {
        Ok(c) => c,
        Err(e) => {
            return HttpResponse::InternalServerError().json(ConsulError::new(e.to_string()));
        }
    };

    // Bound the export before serializing: backends that do not cap
    // `config_find_for_export` could otherwise return an entire namespace.
    if let Err(msg) = check_export_size(storage_configs.len()) {
        return HttpResponse::InternalServerError().json(ConsulError::new(msg));
    }

    if storage_configs.is_empty() {
        return HttpResponse::Ok().json(Vec::<ConsulKVExportItem>::new());
    }

    // Convert to ConfigAllInfo for the existing export function
    let configs: Vec<batata_config::model::ConfigAllInfo> =
        storage_configs.into_iter().map(Into::into).collect();

    // Create Consul JSON
    let json_data =
        match batata_config::service::export::create_consul_export_json(configs, &namespace_id) {
            Ok(j) => j,
            Err(e) => {
                return HttpResponse::InternalServerError().json(ConsulError::new(e.to_string()));
            }
        };

    HttpResponse::Ok()
        .content_type("application/json")
        .body(json_data)
}

/// PUT /v1/kv/import
/// Import configurations from Consul format
pub async fn import_kv(
    data: web::Data<AppState>,
    acl_service: web::Data<AclService>,
    req: HttpRequest,
    query: web::Query<ConsulImportRequest>,
    body: web::Json<Vec<ConsulKVExportItem>>,
) -> HttpResponse {
    // Check ACL authorization for key write
    let authz = acl_service
        .authorize_request(&req, ResourceType::Key, "", true)
        .await;
    if !authz.allowed {
        return HttpResponse::Forbidden().json(ConsulError::new(&authz.reason));
    }

    let namespace_id = query
        .namespace_id
        .clone()
        .unwrap_or_else(|| "public".to_string());
    let items = body.into_inner();

    if items.is_empty() {
        return HttpResponse::Ok().json(ConsulImportResult::default());
    }

    // Serialize items back to JSON for parsing
    let json_data = match serde_json::to_vec(&items) {
        Ok(j) => j,
        Err(e) => return HttpResponse::BadRequest().json(ConsulError::new(e.to_string())),
    };

    // Parse Consul JSON to config items
    let config_items = match config_import::parse_consul_import_json(&json_data, &namespace_id) {
        Ok(i) => i,
        Err(e) => return HttpResponse::BadRequest().json(ConsulError::new(e.to_string())),
    };

    // Get user info from connection (Consul API doesn't have auth context like Batata)
    let src_user = "consul-import".to_string();
    let src_ip = req
        .connection_info()
        .realip_remote_addr()
        .unwrap_or("unknown")
        .to_string();

    // Import configs using persistence
    let persistence = data.persistence();
    let result =
        match import_with_persistence(persistence, config_items, &namespace_id, &src_user, &src_ip)
            .await
        {
            Ok(r) => r,
            Err(e) => {
                return HttpResponse::InternalServerError().json(ConsulError::new(e.to_string()));
            }
        };

    HttpResponse::Ok().json(result)
}

/// Import configs using the persistence service (Consul always uses Overwrite policy)
async fn import_with_persistence(
    persistence: &dyn batata_persistence::PersistenceService,
    items: Vec<crate::config::export_model::ConfigImportItem>,
    target_namespace_id: &str,
    src_user: &str,
    src_ip: &str,
) -> anyhow::Result<ConsulImportResult> {
    use crate::config::export_model::ImportFailItem;

    let mut result = ConsulImportResult::default();

    for item in items {
        let namespace_id = if item.namespace_id.is_empty() {
            target_namespace_id.to_string()
        } else {
            item.namespace_id.clone()
        };

        match persistence
            .config_create_or_update(
                &item.data_id,
                &item.group,
                &namespace_id,
                &item.content,
                &item.app_name,
                src_user,
                src_ip,
                &item.config_tags,
                &item.desc,
                "",
                "",
                &item.config_type,
                "",
                &item.encrypted_data_key,
                None,
            )
            .await
        {
            Ok(_) => {
                result.success_count += 1;
            }
            Err(e) => {
                result.fail_count += 1;
                result.fail_data.push(ImportFailItem {
                    data_id: item.data_id.clone(),
                    group: item.group.clone(),
                    reason: e.to_string(),
                });
            }
        }
    }

    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_export_size_allows_within_cap() {
        // Success path: empty and exactly-at-cap results are accepted.
        assert!(check_export_size(0).is_ok());
        assert!(check_export_size(MAX_EXPORT_CONFIGS).is_ok());
    }

    #[test]
    fn check_export_size_rejects_over_cap() {
        // Guard: an over-cap export must be rejected rather than silently
        // serialized. Removing the cap check makes this assertion fail.
        let err = check_export_size(MAX_EXPORT_CONFIGS + 1).unwrap_err();
        assert!(err.contains("narrow the query"));
    }
}
