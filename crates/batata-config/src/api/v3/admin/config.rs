//! V3 Admin config management endpoints

use std::collections::HashMap;
use std::str::FromStr;
use std::sync::Arc;

use actix_multipart::Multipart;
use actix_web::{
    HttpMessage, HttpRequest, HttpResponse, Responder, delete, get, http::StatusCode, post, put,
    web,
};
use batata_api::config::ConfigCloneInfo;
use batata_common::datetime::{DateTimeExt, Utc};
use batata_persistence::model::ConfigGrayStorageData;
use futures::StreamExt;
use serde::Deserialize;

use batata_common::IdentityContext;
use batata_common::{DEFAULT_NAMESPACE_ID, default_page_no, default_page_size_small, is_valid};
use batata_plugin::spi::{ConfigChangeRequest, ConfigPointcut, ExecuteType};
use batata_server_common::{
    ActionTypes, ApiType, Secured, SignType, error, model, model::AppState, secured,
};

use crate::{
    api::config_model::{ConfigBasicInfo, ConfigDetailInfo, ConfigGrayInfo},
    model::{
        config::{ConfigForm, ConfigType, normalize_change_message},
        export::{ExportRequest, ImportRequest, ImportResult},
    },
    service,
    service::notifier::ConfigChangeNotifier,
};

#[allow(dead_code)]
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SearchPageParam {
    #[serde(flatten)]
    config_form: ConfigForm,
    pub page_no: u64,
    pub page_size: u64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListConfigParam {
    #[serde(flatten)]
    config_form: ConfigForm,
    #[serde(default = "default_page_no")]
    pub page_no: u64,
    #[serde(default = "default_page_size_small")]
    pub page_size: u64,
    #[serde(default = "default_search")]
    pub _search: String,
    #[serde(default)]
    pub config_detail: String,
}

fn default_search() -> String {
    "blur".to_string()
}

/// GET /v3/admin/cs/config
#[get("")]
async fn get_config(
    req: HttpRequest,
    data: web::Data<AppState>,
    params: web::Query<ConfigForm>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Read)
            .sign_type(SignType::Config)
            .api_type(ApiType::AdminApi)
            .build()
    );

    let namespace_id = if params.namespace_id.is_empty() {
        DEFAULT_NAMESPACE_ID.to_string()
    } else {
        params.namespace_id.clone()
    };

    let result = match data
        .persistence()
        .config_find_one(&params.data_id, &params.group_name, &namespace_id)
        .await
    {
        Ok(config) => config.map(ConfigDetailInfo::from),
        Err(e) => {
            return model::common::Result::<String>::http_response(
                500,
                error::SERVER_ERROR.code,
                e.to_string(),
                String::new(),
            );
        }
    };

    model::common::Result::<Option<ConfigDetailInfo>>::http_success(result)
}

/// GET /v3/admin/cs/config/list
#[get("list")]
async fn list_configs(
    req: HttpRequest,
    data: web::Data<AppState>,
    params: web::Query<ListConfigParam>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Read)
            .sign_type(SignType::Config)
            .api_type(ApiType::AdminApi)
            .build()
    );

    let mut namespace_id = params.config_form.namespace_id.clone();
    if namespace_id.is_empty() {
        namespace_id = DEFAULT_NAMESPACE_ID.to_string();
    }

    // Strip wildcard '*' characters used by blur search mode
    // (nacos maintainer-client wraps patterns with * for blur search, e.g. "*pattern*")
    let data_id = params.config_form.data_id.replace('*', "");
    let group_name = params.config_form.group_name.replace('*', "");

    let tags: Vec<String> = if !params.config_form.config_tags.is_empty() {
        params
            .config_form
            .config_tags
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect()
    } else {
        Vec::new()
    };

    let types: Vec<String> = if !params.config_form.r#type.is_empty() {
        params
            .config_form
            .r#type
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect()
    } else {
        Vec::new()
    };

    match data
        .persistence()
        .config_search_page(
            params.page_no,
            params.page_size,
            &namespace_id,
            &data_id,
            &group_name,
            &params.config_form.app_name,
            tags,
            types,
            &params.config_detail,
        )
        .await
    {
        Ok(page) => {
            let api_page = batata_api::Page::<ConfigBasicInfo>::new(
                page.total_count,
                page.page_number,
                params.page_size,
                page.page_items
                    .into_iter()
                    .map(ConfigBasicInfo::from)
                    .collect(),
            );
            model::common::Result::<batata_api::Page<ConfigBasicInfo>>::http_success(api_page)
        }
        Err(e) => {
            tracing::error!(error = %e, "Failed to list configs");
            model::common::Result::<String>::http_response(
                500,
                error::SERVER_ERROR.code,
                e.to_string(),
                String::new(),
            )
        }
    }
}

/// POST /v3/admin/cs/config
///
/// Also handles beta/gray publishing when `betaIps` HTTP header is present
/// (nacos maintainer-client sends betaIps as a header on this same endpoint).
#[post("")]
async fn create_config(
    req: HttpRequest,
    data: web::Data<AppState>,
    notifier: web::Data<Arc<ConfigChangeNotifier>>,
    form: web::Form<ConfigForm>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Write)
            .sign_type(SignType::Config)
            .api_type(ApiType::AdminApi)
            .build()
    );

    if form.data_id.is_empty() {
        return model::common::Result::<String>::http_response(
            StatusCode::BAD_REQUEST.as_u16(),
            error::PARAMETER_MISSING.code,
            error::PARAMETER_MISSING.message.to_string(),
            "Required parameter 'dataId' type String is not present",
        );
    }

    if !is_valid(&form.data_id) {
        return model::common::Result::<String>::http_response(
            StatusCode::BAD_REQUEST.as_u16(),
            error::PARAMETER_VALIDATE_ERROR.code,
            error::PARAMETER_VALIDATE_ERROR.message.to_string(),
            format!("invalid dataId : {}", form.data_id),
        );
    }

    if form.group_name.is_empty() {
        return model::common::Result::<String>::http_response(
            StatusCode::BAD_REQUEST.as_u16(),
            error::PARAMETER_MISSING.code,
            error::PARAMETER_MISSING.message.to_string(),
            "Required parameter 'groupName' type String is not present",
        );
    }

    if !is_valid(&form.group_name) {
        return model::common::Result::<String>::http_response(
            StatusCode::BAD_REQUEST.as_u16(),
            error::PARAMETER_VALIDATE_ERROR.code,
            error::PARAMETER_VALIDATE_ERROR.message.to_string(),
            format!("invalid group : {}", form.group_name),
        );
    }

    if form.content.is_empty() {
        return model::common::Result::<String>::http_response(
            StatusCode::BAD_REQUEST.as_u16(),
            error::PARAMETER_MISSING.code,
            error::PARAMETER_MISSING.message.to_string(),
            "Required parameter 'content' type String is not present",
        );
    }

    if form.content.chars().count() > data.configuration.max_content() as usize {
        return model::common::Result::<String>::http_response(
            StatusCode::BAD_REQUEST.as_u16(),
            error::PARAMETER_VALIDATE_ERROR.code,
            error::PARAMETER_VALIDATE_ERROR.message.to_string(),
            format!("invalid content, over {}", data.configuration.max_content()),
        );
    }

    let change_message = match normalize_change_message(form.change_message.clone()) {
        Ok(message) => message,
        Err(message) => {
            return model::common::Result::<String>::http_response(
                StatusCode::BAD_REQUEST.as_u16(),
                error::PARAMETER_VALIDATE_ERROR.code,
                error::PARAMETER_VALIDATE_ERROR.message.to_string(),
                message,
            );
        }
    };

    let mut config_form = form.into_inner();
    if config_form.namespace_id.is_empty() {
        config_form.namespace_id = DEFAULT_NAMESPACE_ID.to_string();
    }
    config_form.namespace_id = config_form.namespace_id.trim().to_string();
    config_form.r#type = ConfigType::from_str(&config_form.r#type)
        .unwrap_or_default()
        .to_string();

    let src_user = match req.extensions().get::<IdentityContext>() {
        Some(ctx) => config_form
            .src_user
            .take()
            .unwrap_or_else(|| ctx.username.clone()),
        None => config_form.src_user.take().unwrap_or_default(),
    };

    let src_ip = req
        .connection_info()
        .realip_remote_addr()
        .unwrap_or_default()
        .to_owned();

    // Check for betaIps header — if present, publish as gray/beta config
    // (Nacos maintainer-client sends betaIps as an HTTP header on the same endpoint)
    let beta_ips = req
        .headers()
        .get("betaIps")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();

    if !beta_ips.is_empty() {
        let gray_rule_info = crate::model::gray_rule::GrayRulePersistInfo::new_beta(
            &beta_ips,
            crate::model::gray_rule::BetaGrayRule::PRIORITY,
        );
        let gray_rule = match gray_rule_info.to_json() {
            Ok(json) => json,
            Err(e) => {
                return model::common::Result::<String>::http_response(
                    StatusCode::INTERNAL_SERVER_ERROR.as_u16(),
                    error::SERVER_ERROR.code,
                    error::SERVER_ERROR.message.to_string(),
                    format!("Failed to serialize gray rule: {}", e),
                );
            }
        };

        if let Err(e) = data
            .persistence()
            .config_create_or_update_gray(
                &config_form.data_id,
                &config_form.group_name,
                &config_form.namespace_id,
                &config_form.content,
                "beta",
                &gray_rule,
                &src_user,
                &src_ip,
                &config_form.app_name,
                &config_form.encrypted_data_key.unwrap_or_default(),
                None,
            )
            .await
        {
            return model::common::Result::<String>::http_response(
                500,
                error::SERVER_ERROR.code,
                e.to_string(),
                String::new(),
            );
        }

        return model::common::Result::<bool>::http_success(true);
    }

    // Handle tag-based gray config publish (aligned with Nacos ConfigOperationService)
    let tag = config_form.tag.as_deref().unwrap_or("").trim();
    if !tag.is_empty() {
        let gray_name = format!("tag_{}", tag);
        let gray_rule_info = crate::model::gray_rule::GrayRulePersistInfo::new_tag(
            tag,
            crate::model::gray_rule::TagGrayRule::PRIORITY,
        );
        let gray_rule = match gray_rule_info.to_json() {
            Ok(json) => json,
            Err(e) => {
                return model::common::Result::<String>::http_response(
                    StatusCode::INTERNAL_SERVER_ERROR.as_u16(),
                    error::SERVER_ERROR.code,
                    error::SERVER_ERROR.message.to_string(),
                    format!("Failed to serialize gray rule: {}", e),
                );
            }
        };

        // Check max gray version count
        if let Ok(grays) = data
            .persistence()
            .config_find_all_grays(
                &config_form.data_id,
                &config_form.group_name,
                &config_form.namespace_id,
            )
            .await
            && !grays.iter().any(|g| g.gray_name == gray_name)
            && grays.len() >= 10
        {
            return model::common::Result::<String>::http_response(
                StatusCode::BAD_REQUEST.as_u16(),
                error::CONFIG_GRAY_OVER_MAX_VERSION_COUNT.code,
                "gray config version is over max count: 10".to_string(),
                String::new(),
            );
        }

        if let Err(e) = data
            .persistence()
            .config_create_or_update_gray(
                &config_form.data_id,
                &config_form.group_name,
                &config_form.namespace_id,
                &config_form.content,
                &gray_name,
                &gray_rule,
                &src_user,
                &src_ip,
                &config_form.app_name,
                &config_form.encrypted_data_key.unwrap_or_default(),
                None,
            )
            .await
        {
            return model::common::Result::<String>::http_response(
                500,
                error::SERVER_ERROR.code,
                e.to_string(),
                String::new(),
            );
        }

        return model::common::Result::<bool>::http_success(true);
    }

    let result = data
        .persistence()
        .config_create_or_update_with_change_message(
            &config_form.data_id,
            &config_form.group_name,
            &config_form.namespace_id,
            &config_form.content,
            &config_form.app_name,
            &src_user,
            &src_ip,
            &config_form.config_tags,
            &config_form.desc,
            &config_form.r#use.unwrap_or_default(),
            &config_form.effect.unwrap_or_default(),
            &config_form.r#type,
            &config_form.schema.unwrap_or_default(),
            &config_form.encrypted_data_key.unwrap_or_default(),
            None,
            change_message.as_deref(),
        )
        .await;

    if result.is_ok() {
        notifier.notify_publish(
            &config_form.namespace_id,
            &config_form.group_name,
            &config_form.data_id,
            &config_form.config_tags,
        );
    }

    model::common::Result::<bool>::http_success(true)
}

/// PUT /v3/admin/cs/config
#[put("")]
async fn update_config(
    req: HttpRequest,
    data: web::Data<AppState>,
    notifier: web::Data<Arc<ConfigChangeNotifier>>,
    form: web::Form<ConfigForm>,
) -> impl Responder {
    // Same as create - Nacos create_or_update semantics
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Write)
            .sign_type(SignType::Config)
            .api_type(ApiType::AdminApi)
            .build()
    );

    if form.data_id.is_empty() || form.group_name.is_empty() || form.content.is_empty() {
        return model::common::Result::<String>::http_response(
            StatusCode::BAD_REQUEST.as_u16(),
            error::PARAMETER_MISSING.code,
            error::PARAMETER_MISSING.message.to_string(),
            "Required parameters 'dataId', 'groupName', 'content' are missing",
        );
    }

    if !is_valid(&form.data_id) {
        return model::common::Result::<String>::http_response(
            StatusCode::BAD_REQUEST.as_u16(),
            error::PARAMETER_VALIDATE_ERROR.code,
            error::PARAMETER_VALIDATE_ERROR.message.to_string(),
            format!("invalid dataId : {}", form.data_id),
        );
    }

    if !is_valid(&form.group_name) {
        return model::common::Result::<String>::http_response(
            StatusCode::BAD_REQUEST.as_u16(),
            error::PARAMETER_VALIDATE_ERROR.code,
            error::PARAMETER_VALIDATE_ERROR.message.to_string(),
            format!("invalid group : {}", form.group_name),
        );
    }

    let change_message = match normalize_change_message(form.change_message.clone()) {
        Ok(message) => message,
        Err(message) => {
            return model::common::Result::<String>::http_response(
                StatusCode::BAD_REQUEST.as_u16(),
                error::PARAMETER_VALIDATE_ERROR.code,
                error::PARAMETER_VALIDATE_ERROR.message.to_string(),
                message,
            );
        }
    };

    let mut config_form = form.into_inner();
    if config_form.namespace_id.is_empty() {
        config_form.namespace_id = DEFAULT_NAMESPACE_ID.to_string();
    }
    config_form.namespace_id = config_form.namespace_id.trim().to_string();
    config_form.r#type = ConfigType::from_str(&config_form.r#type)
        .unwrap_or_default()
        .to_string();

    let src_user = match req.extensions().get::<IdentityContext>() {
        Some(ctx) => config_form
            .src_user
            .take()
            .unwrap_or_else(|| ctx.username.clone()),
        None => config_form.src_user.take().unwrap_or_default(),
    };
    let src_ip = req
        .connection_info()
        .realip_remote_addr()
        .unwrap_or_default()
        .to_owned();

    let result = data
        .persistence()
        .config_create_or_update_with_change_message(
            &config_form.data_id,
            &config_form.group_name,
            &config_form.namespace_id,
            &config_form.content,
            &config_form.app_name,
            &src_user,
            &src_ip,
            &config_form.config_tags,
            &config_form.desc,
            &config_form.r#use.unwrap_or_default(),
            &config_form.effect.unwrap_or_default(),
            &config_form.r#type,
            &config_form.schema.unwrap_or_default(),
            &config_form.encrypted_data_key.unwrap_or_default(),
            None,
            change_message.as_deref(),
        )
        .await;

    if result.is_ok() {
        notifier.notify_publish(
            &config_form.namespace_id,
            &config_form.group_name,
            &config_form.data_id,
            &config_form.config_tags,
        );
    }

    model::common::Result::<bool>::http_success(true)
}

/// DELETE /v3/admin/cs/config
#[delete("")]
async fn delete_config(
    req: HttpRequest,
    data: web::Data<AppState>,
    notifier: web::Data<Arc<ConfigChangeNotifier>>,
    params: web::Query<ConfigForm>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Write)
            .sign_type(SignType::Config)
            .api_type(ApiType::AdminApi)
            .build()
    );

    if params.data_id.is_empty() || params.group_name.is_empty() {
        return model::common::Result::<String>::http_response(
            StatusCode::BAD_REQUEST.as_u16(),
            error::PARAMETER_MISSING.code,
            error::PARAMETER_MISSING.message.to_string(),
            "Required parameters 'dataId', 'groupName' are missing",
        );
    }

    if !is_valid(&params.data_id) || !is_valid(&params.group_name) {
        return model::common::Result::<String>::http_response(
            StatusCode::BAD_REQUEST.as_u16(),
            error::PARAMETER_VALIDATE_ERROR.code,
            error::PARAMETER_VALIDATE_ERROR.message.to_string(),
            "invalid dataId or group",
        );
    }

    let namespace_id = if params.namespace_id.is_empty() {
        DEFAULT_NAMESPACE_ID.to_string()
    } else {
        params.namespace_id.clone()
    };

    let client_ip = req
        .connection_info()
        .realip_remote_addr()
        .unwrap_or_default()
        .to_owned();

    let src_user = req
        .extensions()
        .get::<IdentityContext>()
        .map(|ctx| ctx.username.clone())
        .unwrap_or_default();

    if let Err(e) = data
        .persistence()
        .config_delete(
            &params.data_id,
            &params.group_name,
            &namespace_id,
            "",
            &client_ip,
            &src_user,
        )
        .await
    {
        return model::common::Result::<String>::http_response(
            500,
            error::SERVER_ERROR.code,
            e.to_string(),
            String::new(),
        );
    }

    // Notify long-polling HTTP listeners about config deletion
    notifier.notify_change(&namespace_id, &params.group_name, &params.data_id);

    model::common::Result::<bool>::http_success(true)
}

/// Maximum size of an uploaded configuration archive (10 MiB).
const MAX_IMPORT_BYTES: usize = 10 * 1024 * 1024;

/// Outcome of reading the multipart upload for `import_config`.
#[derive(Debug, PartialEq, Eq)]
enum ImportUploadError {
    /// The multipart stream (or a field) failed to parse.
    Read(String),
    /// The upload exceeded [`MAX_IMPORT_BYTES`].
    TooLarge,
    /// No `file` field was present, or it was empty.
    Missing,
}

/// Read the `file` part of an import upload.
///
/// Errors must not be swallowed: `while let Some(Ok(..))` used to stop on the
/// first error and report a successful import of a truncated archive.
async fn read_import_upload(mut payload: Multipart) -> Result<Vec<u8>, ImportUploadError> {
    let mut file_data: Vec<u8> = Vec::new();
    let mut found_file = false;

    loop {
        let mut field = match payload.next().await {
            Some(Ok(field)) => field,
            Some(Err(e)) => {
                return Err(ImportUploadError::Read(format!(
                    "multipart read failed: {e}"
                )));
            }
            None => break,
        };

        let is_file = field
            .content_disposition()
            .and_then(|cd| cd.get_name())
            .is_some_and(|name| name == "file");
        if !is_file {
            continue;
        }
        found_file = true;

        loop {
            match field.next().await {
                Some(Ok(chunk)) => {
                    if file_data.len().saturating_add(chunk.len()) > MAX_IMPORT_BYTES {
                        return Err(ImportUploadError::TooLarge);
                    }
                    file_data.extend_from_slice(&chunk);
                }
                Some(Err(e)) => {
                    return Err(ImportUploadError::Read(format!(
                        "upload chunk read failed: {e}"
                    )));
                }
                None => break,
            }
        }
        break;
    }

    if !found_file || file_data.is_empty() {
        return Err(ImportUploadError::Missing);
    }
    Ok(file_data)
}

/// POST /v3/admin/cs/config/import
#[post("import")]
async fn import_config(
    req: HttpRequest,
    data: web::Data<AppState>,
    params: web::Query<ImportRequest>,
    payload: Multipart,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Write)
            .sign_type(SignType::Config)
            .api_type(ApiType::AdminApi)
            .build()
    );

    let namespace_id = if params.namespace_id.is_empty() {
        DEFAULT_NAMESPACE_ID.to_string()
    } else {
        params.namespace_id.clone()
    };

    let policy = params.get_policy();

    let src_user = req
        .extensions()
        .get::<IdentityContext>()
        .map(|ctx| ctx.username.clone())
        .unwrap_or_default();
    let src_ip = req
        .connection_info()
        .realip_remote_addr()
        .unwrap_or_default()
        .to_owned();

    let file_data = match read_import_upload(payload).await {
        Ok(data) => data,
        Err(ImportUploadError::Missing) => {
            return model::common::Result::<ImportResult>::http_response(
                StatusCode::BAD_REQUEST.as_u16(),
                error::PARAMETER_MISSING.code,
                error::PARAMETER_MISSING.message.to_string(),
                "No file uploaded",
            );
        }
        Err(ImportUploadError::TooLarge) => {
            return model::common::Result::<ImportResult>::http_response(
                StatusCode::PAYLOAD_TOO_LARGE.as_u16(),
                error::PARAMETER_VALIDATE_ERROR.code,
                error::PARAMETER_VALIDATE_ERROR.message.to_string(),
                format!("Uploaded file exceeds {} bytes", MAX_IMPORT_BYTES),
            );
        }
        Err(ImportUploadError::Read(message)) => {
            return model::common::Result::<ImportResult>::http_response(
                StatusCode::BAD_REQUEST.as_u16(),
                error::PARAMETER_VALIDATE_ERROR.code,
                error::PARAMETER_VALIDATE_ERROR.message.to_string(),
                message,
            );
        }
    };

    let items = match service::import::parse_nacos_import_zip(&file_data) {
        Ok(i) => i,
        Err(e) => {
            return model::common::Result::<ImportResult>::http_response(
                StatusCode::BAD_REQUEST.as_u16(),
                error::PARAMETER_VALIDATE_ERROR.code,
                error::PARAMETER_VALIDATE_ERROR.message.to_string(),
                format!("Invalid ZIP file: {}", e),
            );
        }
    };

    if items.is_empty() {
        return model::common::Result::<ImportResult>::http_response(
            StatusCode::BAD_REQUEST.as_u16(),
            error::DATA_EMPTY.code,
            error::DATA_EMPTY.message.to_string(),
            "No configurations found in ZIP file",
        );
    }

    // Execute ConfigChangePluginV2 Before hook for Import
    let operator = if src_user.is_empty() {
        "anonymous"
    } else {
        &src_user
    };
    if let Some(plugin_mgr) = data.try_plugin_manager() {
        let mut req = ConfigChangeRequest::new(
            "*",
            "*",
            &namespace_id,
            "",
            ConfigPointcut::Import,
            ExecuteType::Before,
            operator,
        );
        req.client_ip = Some(src_ip.to_string());
        let resp = plugin_mgr.execute_config_change_v2(req).await;
        if !resp.allowed {
            return model::common::Result::<ImportResult>::http_response(
                StatusCode::FORBIDDEN.as_u16(),
                error::SERVER_ERROR.code,
                resp.message.unwrap_or_else(|| "plugin denied".to_string()),
                ImportResult::default(),
            );
        }
        // Apply parameter replacement
        if let Some(modified_req) = resp.request {
            // For batch import, we don't replace individual items but could use modified namespace
            let _ = modified_req;
        }
    }

    let persistence = data.persistence();
    let config_items: Vec<_> = items.into_iter().map(|i| i.into()).collect();
    let result = match import_with_persistence(
        persistence,
        config_items,
        &namespace_id,
        policy,
        &src_user,
        &src_ip,
    )
    .await
    {
        Ok(r) => r,
        Err(e) => {
            return model::common::Result::<String>::http_response(
                500,
                error::SERVER_ERROR.code,
                e.to_string(),
                String::new(),
            );
        }
    };

    // Execute ConfigChangePluginV2 After hook for Import
    if let Some(plugin_mgr) = data.try_plugin_manager() {
        let mut req = ConfigChangeRequest::new(
            "*",
            "*",
            &namespace_id,
            "",
            ConfigPointcut::Import,
            ExecuteType::After,
            operator,
        );
        req.client_ip = Some(src_ip.to_string());
        let _ = plugin_mgr.execute_config_change_v2(req).await;
    }

    model::common::Result::<ImportResult>::http_success(result)
}

/// GET /v3/admin/cs/config/export
#[get("export")]
async fn export_config(
    req: HttpRequest,
    data: web::Data<AppState>,
    params: web::Query<ExportRequest>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Read)
            .sign_type(SignType::Config)
            .api_type(ApiType::AdminApi)
            .build()
    );

    let namespace_id = if params.namespace_id.is_empty() {
        DEFAULT_NAMESPACE_ID.to_string()
    } else {
        params.namespace_id.clone()
    };

    let data_ids = params.data_ids.as_ref().map(|ids| {
        ids.split(',')
            .filter(|s| !s.is_empty())
            .map(|s| s.trim().to_string())
            .collect::<Vec<String>>()
    });

    // Execute ConfigChangePluginV2 Before hook for Export
    let src_user_export = req
        .extensions()
        .get::<IdentityContext>()
        .map(|ctx| ctx.username.clone())
        .unwrap_or_default();
    let src_ip_export = req
        .connection_info()
        .realip_remote_addr()
        .unwrap_or_default()
        .to_owned();
    let operator_export = if src_user_export.is_empty() {
        "anonymous"
    } else {
        &src_user_export
    };
    if let Some(plugin_mgr) = data.try_plugin_manager() {
        let mut req_plugin = ConfigChangeRequest::new(
            "*",
            "*",
            &namespace_id,
            "",
            ConfigPointcut::Export,
            ExecuteType::Before,
            operator_export,
        );
        req_plugin.client_ip = Some(src_ip_export.to_string());
        let resp = plugin_mgr.execute_config_change_v2(req_plugin).await;
        if !resp.allowed {
            return model::common::Result::<String>::http_response(
                StatusCode::FORBIDDEN.as_u16(),
                error::SERVER_ERROR.code,
                resp.message.unwrap_or_else(|| "plugin denied".to_string()),
                String::new(),
            );
        }
    }

    let persistence = data.persistence();
    let storage_configs = match persistence
        .config_find_for_export(
            &namespace_id,
            params.group.as_deref(),
            data_ids,
            params.app_name.as_deref(),
        )
        .await
    {
        Ok(c) => c,
        Err(e) => {
            return model::common::Result::<String>::http_response(
                500,
                error::SERVER_ERROR.code,
                e.to_string(),
                String::new(),
            );
        }
    };

    if storage_configs.is_empty() {
        return HttpResponse::NotFound().body("No configurations found to export");
    }

    // Convert to ConfigAllInfo for the existing export function
    let configs: Vec<crate::model::ConfigAllInfo> =
        storage_configs.into_iter().map(Into::into).collect();

    let zip_data = match service::export::create_nacos_export_zip(configs) {
        Ok(z) => z,
        Err(e) => {
            return model::common::Result::<String>::http_response(
                500,
                error::SERVER_ERROR.code,
                e.to_string(),
                String::new(),
            );
        }
    };

    let filename = format!("batata_config_export_{}.zip", Utc::now().format_compact());

    // Execute ConfigChangePluginV2 After hook for Export
    if let Some(plugin_mgr) = data.try_plugin_manager() {
        let mut req_plugin = ConfigChangeRequest::new(
            "*",
            "*",
            &namespace_id,
            "",
            ConfigPointcut::Export,
            ExecuteType::After,
            operator_export,
        );
        req_plugin.client_ip = Some(src_ip_export.to_string());
        let _ = plugin_mgr.execute_config_change_v2(req_plugin).await;
    }

    HttpResponse::Ok()
        .content_type("application/zip")
        .insert_header((
            "Content-Disposition",
            format!("attachment; filename=\"{}\"", filename),
        ))
        .body(zip_data)
}

/// Import configs using the persistence service instead of direct DB access
async fn import_with_persistence(
    persistence: &dyn batata_persistence::PersistenceService,
    items: Vec<crate::model::export::ConfigImportItem>,
    target_namespace_id: &str,
    policy: crate::model::export::SameConfigPolicy,
    src_user: &str,
    src_ip: &str,
) -> anyhow::Result<ImportResult> {
    use crate::model::export::{ImportFailItem, SameConfigPolicy};

    let mut result = ImportResult::default();

    for item in items {
        let namespace_id = if item.namespace_id.is_empty() {
            target_namespace_id.to_string()
        } else {
            item.namespace_id.clone()
        };

        // Check if config already exists
        let exists = persistence
            .config_find_one(&item.data_id, &item.group, &namespace_id)
            .await?
            .is_some();

        if exists {
            match policy {
                SameConfigPolicy::Abort => {
                    result.fail_count += 1;
                    result.fail_data.push(ImportFailItem {
                        data_id: item.data_id.clone(),
                        group: item.group.clone(),
                        reason: "Configuration already exists".to_string(),
                    });
                    return Ok(result);
                }
                SameConfigPolicy::Skip => {
                    result.skip_count += 1;
                    continue;
                }
                SameConfigPolicy::Overwrite => {
                    // Continue to update
                }
            }
        }

        // Create or update the configuration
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

// ============================================================================
// Config Beta (Gray Release) Admin Endpoints
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BetaQueryParam {
    pub data_id: String,
    #[serde(default)]
    pub group_name: String,
    #[serde(default)]
    pub namespace_id: String,
}

/// Query parameters for the batata-only paginated gray listing endpoint.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BetaListParam {
    #[serde(default)]
    pub page_no: u64,
    #[serde(default)]
    pub page_size: u64,
    #[serde(default)]
    pub data_id: String,
    #[serde(default)]
    pub group_name: String,
    #[serde(default)]
    pub namespace_id: String,
    #[serde(default)]
    pub app_name: String,
}

#[allow(dead_code)]
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BetaPublishForm {
    pub data_id: String,
    #[serde(default)]
    pub group_name: String,
    #[serde(default)]
    pub namespace_id: String,
    pub content: String,
    #[serde(default)]
    pub beta_ips: String,
    #[serde(default)]
    pub app_name: String,
    #[serde(default)]
    pub src_user: String,
    #[serde(default)]
    pub config_tags: String,
    #[serde(default)]
    pub desc: String,
    #[serde(default)]
    pub r#type: String,
    #[serde(default)]
    pub encrypted_data_key: String,
}

/// Map a stored gray row to the API view.
///
/// Upstream `ResponseUtil.transferToConfigGrayInfo` builds `ConfigGrayInfo` from
/// `ConfigInfoGrayWrapper`; batata keeps the same output shape so maintainer
/// clients decode it identically.
fn to_config_gray_info(gray: &ConfigGrayStorageData) -> ConfigGrayInfo {
    ConfigGrayInfo {
        config_detail_info: ConfigDetailInfo {
            config_basic_info: ConfigBasicInfo {
                id: 0,
                namespace_id: gray.tenant.clone(),
                group_name: gray.group.clone(),
                data_id: gray.data_id.clone(),
                md5: gray.md5.clone(),
                r#type: String::new(),
                app_name: gray.app_name.clone(),
                create_time: gray.created_time,
                modify_time: gray.modified_time,
                desc: String::new(),
                config_tags: String::new(),
            },
            content: gray.content.clone(),
            encrypted_data_key: gray.encrypted_data_key.clone(),
            create_user: gray.src_user.clone(),
            create_ip: gray.src_ip.clone(),
        },
        gray_name: gray.gray_name.clone(),
        gray_rule: gray.gray_rule.clone(),
    }
}

/// GET /v3/admin/cs/config/beta/versions
///
/// Lists every gray (beta) version stored for one config, identified by
/// `dataId` + `groupName` + `namespaceId`.
///
/// NOTE: this is a batata extension. Upstream `ConfigControllerV3` only exposes
/// `/beta` (query/publish/stop) and `/gray` (query/publish/stop by `grayName`);
/// it has no endpoint enumerating the gray versions of a config, and the
/// upstream maintainer-client has no such method either. The payload reuses the
/// upstream `ConfigGrayInfo` shape so clients decode it identically.
#[get("beta/versions")]
async fn list_beta_versions(
    req: HttpRequest,
    data: web::Data<AppState>,
    params: web::Query<BetaQueryParam>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Read)
            .sign_type(SignType::Config)
            .api_type(ApiType::AdminApi)
            .build()
    );

    let namespace_id = if params.namespace_id.is_empty() {
        DEFAULT_NAMESPACE_ID.to_string()
    } else {
        params.namespace_id.clone()
    };

    match data
        .persistence()
        .config_find_all_grays(&params.data_id, &params.group_name, &namespace_id)
        .await
    {
        Ok(grays) => {
            let items: Vec<ConfigGrayInfo> = grays.iter().map(to_config_gray_info).collect();
            model::common::Result::<Vec<ConfigGrayInfo>>::http_success(items)
        }
        Err(e) => model::common::Result::<String>::http_response(
            500,
            error::SERVER_ERROR.code,
            e.to_string(),
            String::new(),
        ),
    }
}

/// GET /v3/admin/cs/config/beta/list
///
/// Paginated gray listing; a batata extension like `beta/versions`. The gray
/// store is keyed by `(namespace, group, dataId, grayName)`, so a non-empty
/// `dataId` is required to look anything up: with an empty `dataId` an empty
/// page is returned rather than attempting a namespace-wide scan that the store
/// cannot answer.
#[get("beta/list")]
async fn list_beta_configs(
    req: HttpRequest,
    data: web::Data<AppState>,
    params: web::Query<BetaListParam>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Read)
            .sign_type(SignType::Config)
            .api_type(ApiType::AdminApi)
            .build()
    );

    let namespace_id = if params.namespace_id.is_empty() {
        DEFAULT_NAMESPACE_ID.to_string()
    } else {
        params.namespace_id.clone()
    };

    let page_size = if params.page_size == 0 {
        default_page_size_small()
    } else {
        params.page_size
    };
    let page_no = if params.page_no == 0 {
        default_page_no()
    } else {
        params.page_no
    };

    let grays = if params.data_id.is_empty() {
        Vec::new()
    } else {
        match data
            .persistence()
            .config_find_all_grays(&params.data_id, &params.group_name, &namespace_id)
            .await
        {
            Ok(grays) => grays,
            Err(e) => {
                return model::common::Result::<String>::http_response(
                    500,
                    error::SERVER_ERROR.code,
                    e.to_string(),
                    String::new(),
                );
            }
        }
    };

    let filtered: Vec<ConfigGrayInfo> = grays
        .iter()
        .filter(|g| params.app_name.is_empty() || g.app_name == params.app_name)
        .map(to_config_gray_info)
        .collect();

    let total_count = filtered.len() as u64;
    let offset = (page_no.saturating_sub(1) * page_size) as usize;
    let page_items: Vec<ConfigGrayInfo> = filtered
        .into_iter()
        .skip(offset)
        .take(page_size as usize)
        .collect();

    let page = batata_api::Page::<ConfigGrayInfo>::new(total_count, page_no, page_size, page_items);
    model::common::Result::<batata_api::Page<ConfigGrayInfo>>::http_success(page)
}

/// GET /v3/admin/cs/config/beta
#[get("beta")]
async fn get_beta_config(
    req: HttpRequest,
    data: web::Data<AppState>,
    params: web::Query<BetaQueryParam>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Read)
            .sign_type(SignType::Config)
            .api_type(ApiType::AdminApi)
            .build()
    );

    let namespace_id = if params.namespace_id.is_empty() {
        DEFAULT_NAMESPACE_ID.to_string()
    } else {
        params.namespace_id.clone()
    };

    let result = match data
        .persistence()
        .config_find_gray_one(&params.data_id, &params.group_name, &namespace_id)
        .await
    {
        Ok(config) => config.map(|gray| to_config_gray_info(&gray)),
        Err(e) => {
            return model::common::Result::<String>::http_response(
                500,
                error::SERVER_ERROR.code,
                e.to_string(),
                String::new(),
            );
        }
    };

    gray_query_response(
        result,
        "beta",
        &params.data_id,
        &params.group_name,
        &namespace_id,
    )
}

/// GET /v3/admin/cs/config/gray/info
///
/// Query gray config info by dataId, groupName, and namespaceId.
/// Returns the gray config details including gray name and rule.
#[get("gray/info")]
async fn get_gray_config_info(
    req: HttpRequest,
    data: web::Data<AppState>,
    params: web::Query<BetaQueryParam>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Read)
            .sign_type(SignType::Config)
            .api_type(ApiType::AdminApi)
            .build()
    );

    let namespace_id = if params.namespace_id.is_empty() {
        DEFAULT_NAMESPACE_ID.to_string()
    } else {
        params.namespace_id.clone()
    };

    let result = match data
        .persistence()
        .config_find_gray_one(&params.data_id, &params.group_name, &namespace_id)
        .await
    {
        Ok(config) => config.map(|gray| to_config_gray_info(&gray)),
        Err(e) => {
            return model::common::Result::<String>::http_response(
                500,
                error::SERVER_ERROR.code,
                e.to_string(),
                String::new(),
            );
        }
    };

    gray_query_response(
        result,
        "gray",
        &params.data_id,
        &params.group_name,
        &namespace_id,
    )
}

/// Upstream Nacos 3.3.1 `ConfigControllerV3#queryBeta` and `#queryGray` throw
/// `NacosApiException(NOT_FOUND, RESOURCE_NOT_FOUND, ...)` when no gray version
/// exists. Returning `200 + data:null` diverges from upstream wire behavior.
fn gray_query_response(
    result: Option<ConfigGrayInfo>,
    kind: &str,
    data_id: &str,
    group: &str,
    namespace_id: &str,
) -> HttpResponse {
    match result {
        Some(gray) => model::common::Result::<ConfigGrayInfo>::http_success(gray),
        None => model::common::Result::<String>::http_not_found(
            &error::RESOURCE_NOT_FOUND,
            format!(
                "Config {kind} version not found, dataId={data_id}, group={group}, namespaceId={namespace_id}"
            ),
        ),
    }
}

/// POST /v3/admin/cs/config/beta
#[post("beta")]
async fn publish_beta_config(
    req: HttpRequest,
    data: web::Data<AppState>,
    form: web::Form<BetaPublishForm>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Write)
            .sign_type(SignType::Config)
            .api_type(ApiType::AdminApi)
            .build()
    );

    if form.data_id.is_empty() || form.content.is_empty() {
        return model::common::Result::<String>::http_response(
            StatusCode::BAD_REQUEST.as_u16(),
            error::PARAMETER_MISSING.code,
            error::PARAMETER_MISSING.message.to_string(),
            "Required parameters 'dataId' and 'content' must be present",
        );
    }

    let namespace_id = if form.namespace_id.is_empty() {
        DEFAULT_NAMESPACE_ID.to_string()
    } else {
        form.namespace_id.clone()
    };

    let group_name = if form.group_name.is_empty() {
        "DEFAULT_GROUP".to_string()
    } else {
        form.group_name.clone()
    };

    let src_user = if form.src_user.is_empty() {
        req.extensions()
            .get::<IdentityContext>()
            .map(|ctx| ctx.username.clone())
            .unwrap_or_default()
    } else {
        form.src_user.clone()
    };

    let src_ip = req
        .connection_info()
        .realip_remote_addr()
        .unwrap_or_default()
        .to_owned();

    // Check max gray version count
    if let Ok(grays) = data
        .persistence()
        .config_find_all_grays(&form.data_id, &group_name, &namespace_id)
        .await
        && !grays.iter().any(|g| g.gray_name == "beta")
        && grays.len() >= 10
    {
        return model::common::Result::<String>::http_response(
            StatusCode::BAD_REQUEST.as_u16(),
            error::CONFIG_GRAY_OVER_MAX_VERSION_COUNT.code,
            "gray config version is over max count: 10".to_string(),
            String::new(),
        );
    }

    // Build gray rule from betaIps
    let gray_rule_info = crate::model::gray_rule::GrayRulePersistInfo::new_beta(
        &form.beta_ips,
        crate::model::gray_rule::BetaGrayRule::PRIORITY,
    );
    let gray_rule = match gray_rule_info.to_json() {
        Ok(json) => json,
        Err(e) => {
            return model::common::Result::<String>::http_response(
                StatusCode::INTERNAL_SERVER_ERROR.as_u16(),
                error::SERVER_ERROR.code,
                error::SERVER_ERROR.message.to_string(),
                format!("Failed to serialize gray rule: {}", e),
            );
        }
    };

    if let Err(e) = data
        .persistence()
        .config_create_or_update_gray(
            &form.data_id,
            &group_name,
            &namespace_id,
            &form.content,
            "beta",
            &gray_rule,
            &src_user,
            &src_ip,
            &form.app_name,
            &form.encrypted_data_key,
            None,
        )
        .await
    {
        return model::common::Result::<String>::http_response(
            500,
            error::SERVER_ERROR.code,
            e.to_string(),
            String::new(),
        );
    }

    model::common::Result::<bool>::http_success(true)
}

/// DELETE /v3/admin/cs/config/beta
#[delete("beta")]
async fn stop_beta_config(
    req: HttpRequest,
    data: web::Data<AppState>,
    params: web::Query<BetaQueryParam>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Write)
            .sign_type(SignType::Config)
            .api_type(ApiType::AdminApi)
            .build()
    );

    let namespace_id = if params.namespace_id.is_empty() {
        DEFAULT_NAMESPACE_ID.to_string()
    } else {
        params.namespace_id.clone()
    };

    let client_ip = req
        .connection_info()
        .realip_remote_addr()
        .unwrap_or_default()
        .to_owned();

    let src_user = req
        .extensions()
        .get::<IdentityContext>()
        .map(|ctx| ctx.username.clone())
        .unwrap_or_default();

    if let Err(e) = data
        .persistence()
        .config_delete_gray(
            &params.data_id,
            &params.group_name,
            &namespace_id,
            "beta",
            &client_ip,
            &src_user,
        )
        .await
    {
        return model::common::Result::<String>::http_response(
            500,
            error::SERVER_ERROR.code,
            e.to_string(),
            String::new(),
        );
    }

    model::common::Result::<bool>::http_success(true)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GrayPublishForm {
    pub data_id: String,
    #[serde(default)]
    pub group_name: String,
    #[serde(default)]
    pub namespace_id: String,
    pub content: String,
    #[serde(default)]
    pub beta_ips: String,
    #[serde(default)]
    pub tag: String,
    /// Percentage for percentage-based gray release (0-100)
    #[serde(default)]
    pub percentage: Option<u8>,
    /// CIDR ranges for IP-range gray release (comma-separated, e.g. "10.0.0.0/8,172.16.0.0/12")
    #[serde(default)]
    pub ip_range: String,
    #[serde(default)]
    pub app_name: String,
    #[serde(default)]
    pub src_user: String,
    #[serde(default)]
    pub encrypted_data_key: String,
}

/// POST /v3/admin/cs/config/gray
///
/// Publish a gray config. Supports both beta (IP-based) and tag-based gray releases.
/// If `betaIps` is provided, creates a beta gray config.
/// If `tag` is provided, creates a tag-based gray config.
#[post("gray")]
async fn publish_gray_config(
    req: HttpRequest,
    data: web::Data<AppState>,
    form: web::Form<GrayPublishForm>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Write)
            .sign_type(SignType::Config)
            .api_type(ApiType::AdminApi)
            .build()
    );

    if form.data_id.is_empty() || form.content.is_empty() {
        return model::common::Result::<String>::http_response(
            StatusCode::BAD_REQUEST.as_u16(),
            error::PARAMETER_MISSING.code,
            error::PARAMETER_MISSING.message.to_string(),
            "Required parameters 'dataId' and 'content' must be present",
        );
    }

    let namespace_id = if form.namespace_id.is_empty() {
        DEFAULT_NAMESPACE_ID.to_string()
    } else {
        form.namespace_id.clone()
    };

    let group_name = if form.group_name.is_empty() {
        "DEFAULT_GROUP".to_string()
    } else {
        form.group_name.clone()
    };

    let src_user = if form.src_user.is_empty() {
        req.extensions()
            .get::<IdentityContext>()
            .map(|ctx| ctx.username.clone())
            .unwrap_or_default()
    } else {
        form.src_user.clone()
    };

    let src_ip = req
        .connection_info()
        .realip_remote_addr()
        .unwrap_or_default()
        .to_owned();

    // Determine gray type from parameters (priority: beta > tag > percentage > ipRange)
    let (gray_name, gray_rule_json) = if !form.beta_ips.is_empty() {
        let rule_info = crate::model::gray_rule::GrayRulePersistInfo::new_beta(
            &form.beta_ips,
            crate::model::gray_rule::BetaGrayRule::PRIORITY,
        );
        match rule_info.to_json() {
            Ok(json) => ("beta".to_string(), json),
            Err(e) => {
                return model::common::Result::<String>::http_response(
                    StatusCode::INTERNAL_SERVER_ERROR.as_u16(),
                    error::SERVER_ERROR.code,
                    error::SERVER_ERROR.message.to_string(),
                    format!("Failed to serialize gray rule: {}", e),
                );
            }
        }
    } else if !form.tag.is_empty() {
        let rule_info = crate::model::gray_rule::GrayRulePersistInfo::new_tag(
            &form.tag,
            crate::model::gray_rule::TagGrayRule::PRIORITY,
        );
        match rule_info.to_json() {
            Ok(json) => (format!("tag_{}", form.tag), json),
            Err(e) => {
                return model::common::Result::<String>::http_response(
                    StatusCode::INTERNAL_SERVER_ERROR.as_u16(),
                    error::SERVER_ERROR.code,
                    error::SERVER_ERROR.message.to_string(),
                    format!("Failed to serialize gray rule: {}", e),
                );
            }
        }
    } else if let Some(pct) = form.percentage {
        if pct > 100 {
            return model::common::Result::<String>::http_response(
                StatusCode::BAD_REQUEST.as_u16(),
                error::PARAMETER_MISSING.code,
                error::PARAMETER_MISSING.message.to_string(),
                "Parameter 'percentage' must be between 0 and 100",
            );
        }
        let rule_info = crate::model::gray_rule::GrayRulePersistInfo::new_percentage(
            pct,
            crate::model::gray_rule::PercentageGrayRule::PRIORITY,
        );
        match rule_info.to_json() {
            Ok(json) => (format!("percentage_{}", pct), json),
            Err(e) => {
                return model::common::Result::<String>::http_response(
                    StatusCode::INTERNAL_SERVER_ERROR.as_u16(),
                    error::SERVER_ERROR.code,
                    error::SERVER_ERROR.message.to_string(),
                    format!("Failed to serialize gray rule: {}", e),
                );
            }
        }
    } else if !form.ip_range.is_empty() {
        let rule_info = crate::model::gray_rule::GrayRulePersistInfo::new_ip_range(
            &form.ip_range,
            crate::model::gray_rule::IpRangeGrayRule::PRIORITY,
        );
        match rule_info.to_json() {
            Ok(json) => ("ip_range".to_string(), json),
            Err(e) => {
                return model::common::Result::<String>::http_response(
                    StatusCode::INTERNAL_SERVER_ERROR.as_u16(),
                    error::SERVER_ERROR.code,
                    error::SERVER_ERROR.message.to_string(),
                    format!("Failed to serialize gray rule: {}", e),
                );
            }
        }
    } else {
        return model::common::Result::<String>::http_response(
            StatusCode::BAD_REQUEST.as_u16(),
            error::PARAMETER_MISSING.code,
            error::PARAMETER_MISSING.message.to_string(),
            "One of 'betaIps', 'tag', 'percentage', or 'ipRange' must be provided",
        );
    };

    // Check max gray version count
    if let Ok(grays) = data
        .persistence()
        .config_find_all_grays(&form.data_id, &group_name, &namespace_id)
        .await
        && !grays.iter().any(|g| g.gray_name == gray_name)
        && grays.len() >= 10
    {
        return model::common::Result::<String>::http_response(
            StatusCode::BAD_REQUEST.as_u16(),
            error::CONFIG_GRAY_OVER_MAX_VERSION_COUNT.code,
            "gray config version is over max count: 10".to_string(),
            String::new(),
        );
    }

    if let Err(e) = data
        .persistence()
        .config_create_or_update_gray(
            &form.data_id,
            &group_name,
            &namespace_id,
            &form.content,
            &gray_name,
            &gray_rule_json,
            &src_user,
            &src_ip,
            &form.app_name,
            &form.encrypted_data_key,
            None,
        )
        .await
    {
        return model::common::Result::<String>::http_response(
            500,
            error::SERVER_ERROR.code,
            e.to_string(),
            String::new(),
        );
    }

    model::common::Result::<bool>::http_success(true)
}

/// DELETE /v3/admin/cs/config/gray
#[delete("gray")]
async fn stop_gray_config(
    req: HttpRequest,
    data: web::Data<AppState>,
    params: web::Query<GrayDeleteParam>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Write)
            .sign_type(SignType::Config)
            .api_type(ApiType::AdminApi)
            .build()
    );

    let namespace_id = if params.namespace_id.is_empty() {
        DEFAULT_NAMESPACE_ID.to_string()
    } else {
        params.namespace_id.clone()
    };

    let client_ip = req
        .connection_info()
        .realip_remote_addr()
        .unwrap_or_default()
        .to_owned();

    let src_user = req
        .extensions()
        .get::<IdentityContext>()
        .map(|ctx| ctx.username.clone())
        .unwrap_or_default();

    let gray_name = if !params.gray_name.is_empty() {
        params.gray_name.clone()
    } else {
        "beta".to_string()
    };

    if let Err(e) = data
        .persistence()
        .config_delete_gray(
            &params.data_id,
            &params.group_name,
            &namespace_id,
            &gray_name,
            &client_ip,
            &src_user,
        )
        .await
    {
        return model::common::Result::<String>::http_response(
            500,
            error::SERVER_ERROR.code,
            e.to_string(),
            String::new(),
        );
    }

    model::common::Result::<bool>::http_success(true)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GrayDeleteParam {
    pub data_id: String,
    #[serde(default)]
    pub group_name: String,
    #[serde(default)]
    pub namespace_id: String,
    #[serde(default)]
    pub gray_name: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BatchDeleteParam {
    pub ids: String,
}

/// DELETE /v3/admin/cs/config/batch
#[delete("batch")]
async fn batch_delete_config(
    req: HttpRequest,
    data: web::Data<AppState>,
    params: web::Query<BatchDeleteParam>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Write)
            .sign_type(SignType::Config)
            .api_type(ApiType::AdminApi)
            .build()
    );

    let ids: Vec<i64> = params
        .ids
        .split(',')
        .filter_map(|s| s.trim().parse::<i64>().ok())
        .collect();

    if ids.is_empty() {
        return model::common::Result::<String>::http_response(
            StatusCode::BAD_REQUEST.as_u16(),
            error::PARAMETER_MISSING.code,
            error::PARAMETER_MISSING.message.to_string(),
            "Required parameter 'ids' is missing or invalid",
        );
    }

    let client_ip = req
        .connection_info()
        .realip_remote_addr()
        .unwrap_or_default()
        .to_owned();
    let src_user = req
        .extensions()
        .get::<IdentityContext>()
        .map(|ctx| ctx.username.clone())
        .unwrap_or_default();

    match data
        .persistence()
        .config_batch_delete(&ids, &client_ip, &src_user)
        .await
    {
        Ok(_) => model::common::Result::<bool>::http_success(true),
        Err(e) => {
            tracing::error!(error = %e, "Failed to batch delete configs");
            model::common::Result::<String>::http_response(
                500,
                error::SERVER_ERROR.code,
                e.to_string(),
                String::new(),
            )
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MetadataForm {
    pub data_id: String,
    #[serde(default)]
    pub group_name: String,
    #[serde(default)]
    pub namespace_id: String,
    #[serde(default)]
    pub config_tags: String,
    #[serde(default)]
    pub desc: String,
}

/// PUT /v3/admin/cs/config/metadata
#[put("metadata")]
async fn update_metadata(
    req: HttpRequest,
    data: web::Data<AppState>,
    form: web::Form<MetadataForm>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Write)
            .sign_type(SignType::Config)
            .api_type(ApiType::AdminApi)
            .build()
    );

    if form.data_id.is_empty() || form.group_name.is_empty() {
        return model::common::Result::<String>::http_response(
            StatusCode::BAD_REQUEST.as_u16(),
            error::PARAMETER_MISSING.code,
            error::PARAMETER_MISSING.message.to_string(),
            "Required parameters 'dataId' and 'groupName' must be present",
        );
    }

    let namespace_id = if form.namespace_id.is_empty() {
        DEFAULT_NAMESPACE_ID.to_string()
    } else {
        form.namespace_id.clone()
    };

    match data
        .persistence()
        .config_update_metadata(
            &form.data_id,
            &form.group_name,
            &namespace_id,
            &form.config_tags,
            &form.desc,
        )
        .await
    {
        Ok(_) => model::common::Result::<bool>::http_success(true),
        Err(e) => {
            tracing::error!(error = %e, "Failed to update config metadata");
            model::common::Result::<String>::http_response(
                500,
                error::SERVER_ERROR.code,
                e.to_string(),
                String::new(),
            )
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CloneParam {
    pub namespace_id: String,
    #[serde(default = "default_clone_policy")]
    pub policy: String,
    #[serde(default)]
    pub src_user: Option<String>,
}

fn default_clone_policy() -> String {
    "ABORT".to_string()
}

/// POST /v3/admin/cs/config/clone
#[post("clone")]
async fn clone_config(
    req: HttpRequest,
    data: web::Data<AppState>,
    params: web::Query<CloneParam>,
    body: web::Json<Vec<ConfigCloneInfo>>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Write)
            .sign_type(SignType::Config)
            .api_type(ApiType::AdminApi)
            .build()
    );

    let clone_infos = body.into_inner();
    if clone_infos.is_empty() {
        return model::common::Result::<ImportResult>::http_response(
            StatusCode::BAD_REQUEST.as_u16(),
            error::NO_SELECTED_CONFIG.code,
            error::NO_SELECTED_CONFIG.message.to_string(),
            "No configuration selected",
        );
    }

    let mut namespace_id = params.namespace_id.trim().to_string();
    if namespace_id.is_empty() {
        namespace_id = DEFAULT_NAMESPACE_ID.to_string();
    }

    let src_user = params.src_user.clone().unwrap_or_else(|| {
        req.extensions()
            .get::<IdentityContext>()
            .map(|ctx| ctx.username.clone())
            .unwrap_or_default()
    });
    let src_ip = req
        .connection_info()
        .realip_remote_addr()
        .unwrap_or_default()
        .to_owned();

    // Collect source config IDs
    let ids: Vec<i64> = clone_infos.iter().map(|c| c.config_id).collect();
    let id_map: HashMap<i64, &ConfigCloneInfo> =
        clone_infos.iter().map(|c| (c.config_id, c)).collect();

    // Fetch source configs by IDs
    let persistence = data.persistence();
    let source_configs = match persistence.config_find_by_ids(&ids).await {
        Ok(c) => c,
        Err(e) => {
            return model::common::Result::<String>::http_response(
                500,
                error::SERVER_ERROR.code,
                e.to_string(),
                String::new(),
            );
        }
    };

    if source_configs.is_empty() {
        return model::common::Result::<ImportResult>::http_response(
            StatusCode::BAD_REQUEST.as_u16(),
            error::DATA_EMPTY.code,
            error::DATA_EMPTY.message.to_string(),
            "No configurations found for the given IDs",
        );
    }

    let policy = params
        .policy
        .parse::<crate::model::export::SameConfigPolicy>()
        .unwrap_or_default();

    // Build import items from source configs with clone overrides
    let config_items: Vec<crate::model::export::ConfigImportItem> = source_configs
        .into_iter()
        .map(|config| {
            let clone_info = id_map.get(&config.id);
            let target_data_id = clone_info
                .and_then(|c| {
                    if c.target_data_id.is_empty() {
                        None
                    } else {
                        Some(c.target_data_id.clone())
                    }
                })
                .unwrap_or(config.data_id.clone());
            let target_group = clone_info
                .and_then(|c| {
                    if c.target_group_name.is_empty() {
                        None
                    } else {
                        Some(c.target_group_name.clone())
                    }
                })
                .unwrap_or(config.group.clone());

            crate::model::export::ConfigImportItem {
                data_id: target_data_id,
                group: target_group,
                namespace_id: String::new(), // will be overridden by target_namespace_id
                content: config.content,
                config_type: config.config_type,
                app_name: config.app_name,
                desc: config.desc,
                config_tags: config.config_tags,
                encrypted_data_key: config.encrypted_data_key,
            }
        })
        .collect();

    let result = match import_with_persistence(
        persistence,
        config_items,
        &namespace_id,
        policy,
        &src_user,
        &src_ip,
    )
    .await
    {
        Ok(r) => r,
        Err(e) => {
            return model::common::Result::<String>::http_response(
                500,
                error::SERVER_ERROR.code,
                e.to_string(),
                String::new(),
            );
        }
    };

    model::common::Result::<ImportResult>::http_success(result)
}

/// Builds the Actix web `Scope` of routes for this module.
pub fn routes() -> actix_web::Scope {
    web::scope("/config")
        .service(get_config)
        .service(list_configs)
        .service(create_config)
        .service(update_config)
        .service(delete_config)
        .service(batch_delete_config)
        .service(update_metadata)
        .service(clone_config)
        .service(import_config)
        .service(export_config)
        .service(get_beta_config)
        .service(publish_beta_config)
        .service(stop_beta_config)
        .service(publish_gray_config)
        .service(stop_gray_config)
        .service(get_gray_config_info)
        .service(list_beta_versions)
        .service(list_beta_configs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use actix_multipart::test::create_form_data_payload_and_headers;
    use actix_web::error::PayloadError;
    use actix_web::http::header::{self, HeaderMap, HeaderValue};
    use actix_web::web::Bytes;
    use futures::stream;

    fn multipart_with_file(name: &str, data: Vec<u8>) -> Multipart {
        let (payload, headers) = create_form_data_payload_and_headers(
            name,
            Some("import.zip".to_string()),
            None,
            Bytes::from(data),
        );
        Multipart::new(
            &headers,
            stream::once(async move { Ok::<_, PayloadError>(payload) }),
        )
    }

    #[actix_web::test]
    async fn gray_query_returns_404_when_absent() {
        for kind in ["beta", "gray"] {
            let resp = gray_query_response(None, kind, "app.yml", "DEFAULT_GROUP", "public");
            assert_eq!(resp.status(), actix_web::http::StatusCode::NOT_FOUND);
            let body = actix_web::body::to_bytes(resp.into_body()).await.unwrap();
            let parsed: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(parsed["code"], error::RESOURCE_NOT_FOUND.code);
            assert!(
                parsed["data"]
                    .as_str()
                    .unwrap()
                    .contains("version not found")
            );
        }
    }

    /// Mutant check: changing the 404 branch back to `http_success(None)`
    /// immediately fails `gray_query_returns_404_when_absent`.
    #[actix_web::test]
    async fn gray_query_returns_200_with_gray_when_present() {
        let mut gray = ConfigGrayInfo::default();
        gray.gray_name = "beta".to_string();
        let resp = gray_query_response(Some(gray), "beta", "app.yml", "DEFAULT_GROUP", "public");
        assert_eq!(resp.status(), actix_web::http::StatusCode::OK);
        let body = actix_web::body::to_bytes(resp.into_body()).await.unwrap();
        let parsed: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(parsed["data"]["grayName"], "beta");
    }

    #[actix_web::test]
    async fn import_upload_reads_the_file_field() {
        let payload = multipart_with_file("file", b"zip-bytes".to_vec());
        assert_eq!(read_import_upload(payload).await, Ok(b"zip-bytes".to_vec()));
    }

    #[actix_web::test]
    async fn import_upload_reports_a_missing_file_field() {
        let payload = multipart_with_file("not-file", b"zip-bytes".to_vec());
        assert_eq!(
            read_import_upload(payload).await,
            Err(ImportUploadError::Missing)
        );
    }

    /// Mutant check: removing the `MAX_IMPORT_BYTES` check leaves this as `Ok`.
    #[actix_web::test]
    async fn import_upload_rejects_oversized_archives() {
        let payload = multipart_with_file("file", vec![0_u8; MAX_IMPORT_BYTES + 1]);
        assert_eq!(
            read_import_upload(payload).await,
            Err(ImportUploadError::TooLarge)
        );
    }

    /// Mutant check: restoring `while let Some(Ok(..))` silently swallows the
    /// parse error and reports `Missing` instead of a real read failure.
    #[actix_web::test]
    async fn import_upload_reports_multipart_errors_instead_of_truncating() {
        let mut headers = HeaderMap::new();
        // A multipart content type without a boundary makes the parser fail.
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("multipart/form-data"),
        );
        let payload = Multipart::new(
            &headers,
            stream::once(async { Ok::<_, PayloadError>(Bytes::new()) }),
        );
        assert!(matches!(
            read_import_upload(payload).await,
            Err(ImportUploadError::Read(_))
        ));
    }
}
