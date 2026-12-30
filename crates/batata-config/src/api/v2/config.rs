//! V2 Config API handlers
//!
//! Implements the Batata V2 configuration management API endpoints (Nacos-compatible):
//! - GET /nacos/v2/cs/config - Get config
//! - POST /nacos/v2/cs/config - Publish config
//! - DELETE /nacos/v2/cs/config - Delete config
//! - GET /nacos/v2/cs/config/searchDetail - Search config detail

use batata_common::datetime::DateTimeExt;
use std::sync::Arc;

use actix_web::{HttpRequest, HttpResponse, Responder, delete, get, post, web};
use batata_api::model::Page;
use batata_server_common::{
    ActionTypes, ApiType, Secured, SignType, error,
    model::{AppState, response::Result},
    secured,
};
// Per-write success logs stay at debug: one config benchmark emitted ~173k
// INFO lines (66 MiB on a single cluster node) from these four sites plus the
// default trace subscriber. Failures remain warn!, and success is observable
// again with `RUST_LOG=batata_config=debug`.
use tracing::{debug, warn};

use crate::api::request_identity::{request_src_ip, resolve_src_user};
use crate::model::config::{ConfigBasicInfo, normalize_change_message};
use crate::service::notifier::ConfigChangeNotifier;

/// Default max gray versions per config (overridden by batata.config.gray.version.max_count)
// Default max gray versions per config (overridden by batata.config.gray.version.max_count)
// Kept as reference; actual value read from configuration at runtime.
use super::model::{
    ConfigDeleteParam, ConfigGetParam, ConfigPublishParam, ConfigSearchDetailParam,
};

/// Hard cap on config content size (10 MiB), mirroring Nacos. This bound holds
/// regardless of the configured `max_content` value, so a bad configuration
/// cannot allow unbounded publishes.
const MAX_CONFIG_CONTENT_BYTES: usize = 10 * 1024 * 1024;

/// Validate content size against the hard byte cap and the configurable
/// character limit. Returns a human-readable reason when the content is too
/// large; `None` means the content is acceptable. Kept pure so the guard is
/// unit testable without an `AppState`.
fn content_size_violation(content: &str, configured_max_chars: usize) -> Option<String> {
    if content.len() > MAX_CONFIG_CONTENT_BYTES {
        return Some(format!(
            "config content exceeds hard cap of {} bytes",
            MAX_CONFIG_CONTENT_BYTES
        ));
    }
    if content.chars().count() > configured_max_chars {
        return Some(format!(
            "config content exceeds configured limit of {} characters",
            configured_max_chars
        ));
    }
    None
}

/// Helper to convert ConfigStorageData to ConfigBasicInfo
fn config_storage_to_basic_info(config: batata_persistence::ConfigStorageData) -> ConfigBasicInfo {
    ConfigBasicInfo {
        id: 0,
        namespace_id: config.tenant,
        group_name: config.group,
        data_id: config.data_id,
        md5: config.md5,
        r#type: config.config_type,
        app_name: config.app_name,
        create_time: config.created_time,
        modify_time: config.modified_time,
        desc: config.desc,
        config_tags: config.config_tags,
    }
}

/// Get configuration
///
/// GET /nacos/v2/cs/config
///
/// Retrieves a configuration by dataId, group, and optional namespaceId.
#[get("")]
pub async fn get_config(
    req: HttpRequest,
    data: web::Data<AppState>,
    params: web::Query<ConfigGetParam>,
) -> impl Responder {
    // Validate required parameters
    if params.data_id.is_empty() {
        return Result::<String>::http_response(
            400,
            error::PARAMETER_MISSING.code,
            "Required parameter 'dataId' is missing".to_string(),
            String::new(),
        );
    }

    let Some(group) = params.resolved_group() else {
        return Result::<String>::http_response(
            400,
            error::PARAMETER_MISSING.code,
            "Required parameter 'group' is missing".to_string(),
            String::new(),
        );
    };

    let namespace_id = params.resolved_namespace_id();

    // Check authorization
    let resource = format!("{}:{}:config/{}", namespace_id, group, params.data_id);
    secured!(
        Secured::builder(&req, &data, &resource)
            .action(ActionTypes::Read)
            .sign_type(SignType::Config)
            .api_type(ApiType::OpenApi)
            .build()
    );

    // Get config from persistence service
    let persistence = data.persistence();
    let enc_svc = crate::service::encryption::get_encryption_provider(&data);

    // Build client labels: client IP plus tag (query `tag` wins over the
    // `Vipserver-Tag` header, matching upstream DefaultChainRequestExtractor).
    let client_ip = req
        .connection_info()
        .realip_remote_addr()
        .unwrap_or("unknown")
        .to_string();
    let mut labels = std::collections::HashMap::new();
    labels.insert(
        crate::model::gray_rule::labels::CLIENT_IP.to_string(),
        client_ip,
    );
    let explicit_tag = params.tag.as_deref().map(str::trim).unwrap_or("");
    let header_tag = req
        .headers()
        .get("Vipserver-Tag")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .unwrap_or("");
    if !explicit_tag.is_empty() {
        crate::handler::config_handler::insert_tag_label(&mut labels, explicit_tag);
    } else if !header_tag.is_empty() {
        crate::handler::config_handler::insert_tag_label(&mut labels, header_tag);
    }

    if let Some(matched) = crate::handler::config_handler::find_matching_gray_config(
        persistence,
        &params.data_id,
        &group,
        &namespace_id,
        &labels,
    )
    .await
    {
        let decrypted = enc_svc
            .decrypt_if_needed(
                &params.data_id,
                &matched.content,
                &matched.encrypted_data_key,
            )
            .await;
        let mut builder = HttpResponse::Ok();
        builder.insert_header(("Config-Type", ""));
        builder.insert_header(("Content-MD5", matched.md5.as_str()));
        builder.insert_header(("Cache-Control", "no-cache"));
        builder.insert_header(("Pragma", "no-cache"));
        if matched.rule_type == crate::model::gray_rule::rule_type::BETA {
            builder.insert_header(("isBeta", "true"));
        } else if matched.rule_type == crate::model::gray_rule::rule_type::TAG {
            builder.insert_header((
                "tag",
                crate::handler::config_handler::java_url_encode(&matched.raw_expr),
            ));
        }
        return builder.json(Result::<String>::success(decrypted));
    }

    // Upstream SpecialTagNotFoundHandler: an explicit query `tag` that matches
    // no gray rule returns 404 instead of falling back to the formal config.
    if !explicit_tag.is_empty() {
        return Result::<String>::http_response(
            404,
            error::RESOURCE_NOT_FOUND.code,
            error::RESOURCE_NOT_FOUND.message.to_string(),
            "config data not exist".to_string(),
        );
    }

    // Fall through to formal config query
    match persistence
        .config_find_one(&params.data_id, &group, &namespace_id)
        .await
    {
        Ok(Some(config)) => {
            let decrypted = enc_svc
                .decrypt_if_needed(&params.data_id, &config.content, &config.encrypted_data_key)
                .await;
            HttpResponse::Ok()
                .insert_header(("Config-Type", config.config_type.as_str()))
                .insert_header(("Content-MD5", config.md5.as_str()))
                .insert_header(("Cache-Control", "no-cache"))
                .insert_header(("Pragma", "no-cache"))
                .json(Result::<String>::success(decrypted))
        }
        Ok(None) => Result::<String>::http_response(
            404,
            error::RESOURCE_NOT_FOUND.code,
            error::RESOURCE_NOT_FOUND.message.to_string(),
            "config data not exist".to_string(),
        ),
        Err(e) => {
            warn!(error = %e, "Failed to get config");
            Result::<String>::http_response(
                500,
                error::SERVER_ERROR.code,
                e.to_string(),
                String::new(),
            )
        }
    }
}

/// Extract the publish-time config tags that downstream Istio projections need.
///
/// Kept as a named helper so the wire-to-event propagation is directly testable.
fn publish_config_tags(form: &ConfigPublishParam) -> &str {
    form.config_tags.as_deref().unwrap_or("")
}

/// Publish configuration
///
/// POST /nacos/v2/cs/config
///
/// Creates or updates a configuration.
#[post("")]
pub async fn publish_config(
    req: HttpRequest,
    data: web::Data<AppState>,
    notifier: web::Data<Arc<ConfigChangeNotifier>>,
    form: web::Form<ConfigPublishParam>,
) -> impl Responder {
    // Validate required parameters
    if form.data_id.is_empty() {
        return Result::<String>::http_response(
            400,
            error::PARAMETER_MISSING.code,
            "Required parameter 'dataId' is missing".to_string(),
            String::new(),
        );
    }

    let Some(group) = form.resolved_group() else {
        return Result::<String>::http_response(
            400,
            error::PARAMETER_MISSING.code,
            "Required parameter 'group' is missing".to_string(),
            String::new(),
        );
    };

    if form.content.is_empty() {
        return Result::<String>::http_response(
            400,
            error::PARAMETER_MISSING.code,
            "Required parameter 'content' is missing".to_string(),
            String::new(),
        );
    }

    let change_message = match normalize_change_message(form.change_message.clone()) {
        Ok(message) => message,
        Err(message) => {
            return Result::<String>::http_response(
                400,
                error::PARAMETER_VALIDATE_ERROR.code,
                message,
                String::new(),
            );
        }
    };

    // Enforce a hard byte cap plus the configured character limit. Clamp a
    // misconfigured negative `max_content` to zero so it can never disable the
    // configured check (the hard cap always applies regardless).
    let configured_max_chars = data.configuration.max_content().max(0) as usize;
    if let Some(reason) = content_size_violation(&form.content, configured_max_chars) {
        return Result::<String>::http_response(
            400,
            error::PARAMETER_VALIDATE_ERROR.code,
            reason,
            String::new(),
        );
    }

    if batata_server_api::validation::validate_data_id(&form.data_id).is_err() {
        return Result::<String>::http_response(
            400,
            error::PARAMETER_VALIDATE_ERROR.code,
            format!("invalid dataId : {}", form.data_id),
            String::new(),
        );
    }

    if batata_server_api::validation::validate_group(&group).is_err() {
        return Result::<String>::http_response(
            400,
            error::PARAMETER_VALIDATE_ERROR.code,
            format!("invalid group : {}", group),
            String::new(),
        );
    }

    let namespace_id = form.resolved_namespace_id();

    // Check authorization
    let resource = format!("{}:{}:config/{}", namespace_id, group, form.data_id);
    secured!(
        Secured::builder(&req, &data, &resource)
            .action(ActionTypes::Write)
            .sign_type(SignType::Config)
            .api_type(ApiType::OpenApi)
            .build()
    );

    // Extract client IP from request
    let src_ip = request_src_ip(&req);

    let src_user = resolve_src_user(
        &req,
        &[],
        form.src_user
            .as_deref()
            .filter(|v| !v.trim().is_empty())
            .or(form.username.as_deref()),
    );

    // Read betaIps from request header instead of form body
    let beta_ips = req
        .headers()
        .get("betaIps")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());

    // Read casMd5 from request header for CAS (Compare-And-Swap) support
    let cas_md5 = req
        .headers()
        .get("casMd5")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());

    let persistence = data.persistence();

    // Encrypt content if needed (based on data_id pattern)
    let enc_svc = crate::service::encryption::get_encryption_provider(&data);
    let (encrypted_content, encrypted_key) = enc_svc
        .encrypt_if_needed(&form.data_id, &form.content)
        .await;

    let max_gray_count = data.configuration.config_gray_max_version_count();

    // Handle gray (beta) publish if betaIps is provided
    if let Some(ref beta_ips) = beta_ips
        && !beta_ips.is_empty()
    {
        // Check max gray version count
        if let Ok(grays) = persistence
            .config_find_all_grays(&form.data_id, &group, &namespace_id)
            .await
            && !grays.iter().any(|g| g.gray_name == "beta")
            && grays.len() >= max_gray_count
        {
            return Result::<String>::http_response(
                400,
                error::CONFIG_GRAY_OVER_MAX_VERSION_COUNT.code,
                format!("gray config version is over max count :{max_gray_count}"),
                String::new(),
            );
        }

        let gray_rule_info = crate::model::gray_rule::GrayRulePersistInfo::new_beta(
            beta_ips,
            crate::model::gray_rule::BetaGrayRule::PRIORITY,
        );
        let gray_rule = match gray_rule_info.to_json() {
            Ok(json) => json,
            Err(e) => {
                return Result::<String>::http_response(
                    500,
                    error::SERVER_ERROR.code,
                    format!("Failed to serialize gray rule: {}", e),
                    String::new(),
                );
            }
        };

        match persistence
            .config_create_or_update_gray(
                &form.data_id,
                &group,
                &namespace_id,
                &encrypted_content,
                "beta",
                &gray_rule,
                &src_user,
                &src_ip,
                form.app_name.as_deref().unwrap_or(""),
                &encrypted_key,
                cas_md5.as_deref(),
            )
            .await
        {
            Ok(_) => {
                notifier.notify_change(&namespace_id, &group, &form.data_id);
                debug!(
                    data_id = %form.data_id,
                    group = %group,
                    namespace_id = %namespace_id,
                    "Beta config published successfully"
                );
                return Result::<String>::http_success("ok".to_string());
            }
            Err(e) => {
                warn!(error = %e, "Failed to publish beta config");
                return Result::<String>::http_response(
                    500,
                    error::SERVER_ERROR.code,
                    e.to_string(),
                    String::new(),
                );
            }
        }
    }

    // Handle tag-based gray publish if tag is provided
    if let Some(ref tag) = form.tag
        && !tag.is_empty()
    {
        let gray_name = format!("tag_{}", tag);
        // Check max gray version count
        if let Ok(grays) = persistence
            .config_find_all_grays(&form.data_id, &group, &namespace_id)
            .await
            && !grays.iter().any(|g| g.gray_name == gray_name)
            && grays.len() >= max_gray_count
        {
            return Result::<String>::http_response(
                400,
                error::CONFIG_GRAY_OVER_MAX_VERSION_COUNT.code,
                format!("gray config version is over max count :{max_gray_count}"),
                String::new(),
            );
        }

        let gray_rule_info = crate::model::gray_rule::GrayRulePersistInfo::new_tag(
            tag,
            crate::model::gray_rule::TagGrayRule::PRIORITY,
        );
        let gray_rule = match gray_rule_info.to_json() {
            Ok(json) => json,
            Err(e) => {
                return Result::<String>::http_response(
                    500,
                    error::SERVER_ERROR.code,
                    format!("Failed to serialize gray rule: {}", e),
                    String::new(),
                );
            }
        };

        match persistence
            .config_create_or_update_gray(
                &form.data_id,
                &group,
                &namespace_id,
                &encrypted_content,
                &gray_name,
                &gray_rule,
                &src_user,
                &src_ip,
                form.app_name.as_deref().unwrap_or(""),
                &encrypted_key,
                cas_md5.as_deref(),
            )
            .await
        {
            Ok(_) => {
                notifier.notify_change(&namespace_id, &group, &form.data_id);
                debug!(
                    data_id = %form.data_id,
                    group = %group,
                    namespace_id = %namespace_id,
                    tag = %tag,
                    "Tag gray config published successfully"
                );
                return Result::<String>::http_success("ok".to_string());
            }
            Err(e) => {
                warn!(error = %e, "Failed to publish tag gray config");
                return Result::<String>::http_response(
                    500,
                    error::SERVER_ERROR.code,
                    e.to_string(),
                    String::new(),
                );
            }
        }
    }

    // Normal (formal) config publish
    match persistence
        .config_create_or_update_with_change_message(
            &form.data_id,
            &group,
            &namespace_id,
            &encrypted_content,
            form.app_name.as_deref().unwrap_or(""),
            &src_user,
            &src_ip,
            form.config_tags.as_deref().unwrap_or(""),
            form.desc.as_deref().unwrap_or(""),
            form.r#use.as_deref().unwrap_or(""),
            form.effect.as_deref().unwrap_or(""),
            form.r#type.as_deref().unwrap_or(""),
            form.schema.as_deref().unwrap_or(""),
            &encrypted_key,
            cas_md5.as_deref(),
            change_message.as_deref(),
        )
        .await
    {
        Ok(_) => {
            // Notify long-polling HTTP listeners about config change
            notifier.notify_publish(
                &namespace_id,
                &group,
                &form.data_id,
                publish_config_tags(&form),
            );

            batata_plugin::global_trace_registry().fire_detached(
                batata_plugin::TraceEvent::ConfigPublish {
                    event_time: batata_common::datetime::Utc::now().timestamp_millis(),
                    namespace: namespace_id.to_string(),
                    group: group.clone(),
                    data_id: form.data_id.clone(),
                    client_ip: src_ip.clone(),
                },
            );

            debug!(
                data_id = %form.data_id,
                group = %group,
                namespace_id = %namespace_id,
                "Config published successfully"
            );
            Result::<String>::http_success("ok".to_string())
        }
        Err(e) => {
            warn!(error = %e, "Failed to publish config");
            Result::<String>::http_response(
                500,
                error::SERVER_ERROR.code,
                e.to_string(),
                String::new(),
            )
        }
    }
}

/// Delete configuration
///
/// DELETE /nacos/v2/cs/config
///
/// Deletes a configuration by dataId, group, and optional namespaceId.
#[delete("")]
pub async fn delete_config(
    req: HttpRequest,
    data: web::Data<AppState>,
    notifier: web::Data<Arc<ConfigChangeNotifier>>,
    params: web::Query<ConfigDeleteParam>,
) -> impl Responder {
    // Validate required parameters
    if params.data_id.is_empty() {
        return Result::<String>::http_response(
            400,
            error::PARAMETER_MISSING.code,
            "Required parameter 'dataId' is missing".to_string(),
            String::new(),
        );
    }

    let Some(group) = params.resolved_group() else {
        return Result::<String>::http_response(
            400,
            error::PARAMETER_MISSING.code,
            "Required parameter 'group' is missing".to_string(),
            String::new(),
        );
    };

    if batata_server_api::validation::validate_data_id(&params.data_id).is_err() {
        return Result::<String>::http_response(
            400,
            error::PARAMETER_VALIDATE_ERROR.code,
            format!("invalid dataId : {}", params.data_id),
            String::new(),
        );
    }

    if batata_server_api::validation::validate_group(&group).is_err() {
        return Result::<String>::http_response(
            400,
            error::PARAMETER_VALIDATE_ERROR.code,
            format!("invalid group : {}", group),
            String::new(),
        );
    }

    let namespace_id = params.resolved_namespace_id();

    // Check authorization
    let resource = format!("{}:{}:config/{}", namespace_id, group, params.data_id);
    secured!(
        Secured::builder(&req, &data, &resource)
            .action(ActionTypes::Write)
            .sign_type(SignType::Config)
            .api_type(ApiType::OpenApi)
            .build()
    );

    // Extract client IP from request
    let src_ip = request_src_ip(&req);

    // Delete config using persistence service
    let persistence = data.persistence();
    match persistence
        .config_delete(&params.data_id, &group, &namespace_id, "", &src_ip, "")
        .await
    {
        Ok(_) => {
            // Notify long-polling HTTP listeners about config deletion
            notifier.notify_change(&namespace_id, &group, &params.data_id);

            batata_plugin::global_trace_registry().fire_detached(
                batata_plugin::TraceEvent::ConfigRemove {
                    event_time: batata_common::datetime::Utc::now().timestamp_millis(),
                    namespace: namespace_id.to_string(),
                    group: group.clone(),
                    data_id: params.data_id.clone(),
                    client_ip: src_ip.clone(),
                },
            );

            debug!(
                data_id = %params.data_id,
                group = %group,
                namespace_id = %namespace_id,
                "Config deleted successfully"
            );
            Result::<String>::http_success("ok".to_string())
        }
        Err(e) => {
            warn!(error = %e, "Failed to delete config");
            Result::<String>::http_response(
                500,
                error::SERVER_ERROR.code,
                e.to_string(),
                String::new(),
            )
        }
    }
}

/// Search config detail
///
/// GET /nacos/v2/cs/config/searchDetail
///
/// Searches configs with pagination and filtering.
#[get("searchDetail")]
pub async fn search_config_detail(
    req: HttpRequest,
    data: web::Data<AppState>,
    params: web::Query<ConfigSearchDetailParam>,
) -> impl Responder {
    let namespace_id = params.resolved_namespace_id();
    // Group is an optional filter here; an absent value means "any group".
    let group = params.resolved_group().unwrap_or_default();

    // Check authorization
    let resource = format!("{}:*:config/*", namespace_id);
    secured!(
        Secured::builder(&req, &data, &resource)
            .action(ActionTypes::Read)
            .sign_type(SignType::Config)
            .api_type(ApiType::OpenApi)
            .build()
    );

    let tags: Vec<String> = params
        .config_tags
        .as_deref()
        .unwrap_or("")
        .split(',')
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .collect();

    let types: Vec<String> = params
        .config_type
        .as_deref()
        .unwrap_or("")
        .split(',')
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .collect();

    let persistence = data.persistence();
    match persistence
        .config_search_page(
            params.page_no,
            params.page_size,
            &namespace_id,
            params.data_id.as_deref().unwrap_or(""),
            &group,
            params.app_name.as_deref().unwrap_or(""),
            tags,
            types,
            params.content.as_deref().unwrap_or(""),
            false,
        )
        .await
    {
        Ok(page) => {
            // Convert Page<ConfigStorageData> to Page<ConfigBasicInfo>
            let result_page = Page {
                total_count: page.total_count,
                page_number: page.page_number,
                pages_available: page.pages_available,
                page_items: page
                    .page_items
                    .into_iter()
                    .map(config_storage_to_basic_info)
                    .collect(),
            };
            Result::<Page<ConfigBasicInfo>>::http_success(result_page)
        }
        Err(e) => {
            warn!(error = %e, "Failed to search config detail");
            Result::<Page<ConfigBasicInfo>>::http_response(
                500,
                error::SERVER_ERROR.code,
                e.to_string(),
                Page::<ConfigBasicInfo>::default(),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Mutant-checkable: removing either the hard-cap check or the configured
    // limit check makes one of the "over" tests fail; the success path is
    // covered by the within-limits and exact-boundary cases.
    #[test]
    fn test_publish_config_tags_propagates_wire_value() {
        let form: ConfigPublishParam = serde_json::from_value(serde_json::json!({
            "dataId": "vs-web.yaml",
            "content": "kind: VirtualService",
            "configTags": "canary, virtual-service",
        }))
        .expect("publish form");
        assert_eq!(publish_config_tags(&form), "canary, virtual-service");
    }

    #[test]
    fn test_content_size_violation_under_and_at_boundary_ok() {
        assert!(content_size_violation("small config", 100).is_none());
        let at_hard_cap = "x".repeat(MAX_CONFIG_CONTENT_BYTES);
        assert!(
            content_size_violation(&at_hard_cap, MAX_CONFIG_CONTENT_BYTES).is_none(),
            "content exactly at the hard cap must be accepted"
        );
    }

    #[test]
    fn test_content_size_violation_hard_cap_even_with_loose_config() {
        // Configured limit is larger than the hard cap; the hard cap must still win.
        let over = "x".repeat(MAX_CONFIG_CONTENT_BYTES + 1);
        let reason = content_size_violation(&over, MAX_CONFIG_CONTENT_BYTES * 2);
        assert!(
            reason.is_some(),
            "hard byte cap must reject oversized content"
        );
        assert!(reason.unwrap().contains("hard cap"));
    }

    #[test]
    fn test_content_size_violation_configured_limit_when_stricter() {
        let reason = content_size_violation("abcdef", 5);
        assert!(
            reason.is_some(),
            "configured character limit must reject longer content"
        );
        assert!(reason.unwrap().contains("configured limit"));
    }

    /// Architecture guard: reverting any per-write success log to `info!`
    /// brings back the 66 MiB/cluster-node log volume that the perf stage
    /// used to produce. The test module itself is excluded so its own
    /// literals cannot mask a regression.
    #[test]
    fn per_write_success_logs_stay_at_debug() {
        let src = include_str!("config.rs");
        let tests_start = src
            .find("#[cfg(test)]\nmod tests")
            .expect("tests module must exist");
        let production = &src[..tests_start];
        assert!(
            production.contains("use tracing::{debug, warn};"),
            "the debug macro must stay imported"
        );
        assert!(
            !production.contains("info!("),
            "per-write success logs must not be INFO"
        );
        assert_eq!(
            production.matches("debug!(").count(),
            4,
            "all four write-success logs (publish/beta/gray/delete) must be debug"
        );
    }
}
