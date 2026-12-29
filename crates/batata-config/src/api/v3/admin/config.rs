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
use serde::de::DeserializeOwned;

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
    #[serde(default = "default_page_no_i64")]
    pub page_no: i64,
    #[serde(default = "default_page_size_i64")]
    pub page_size: i64,
    #[serde(default = "default_search")]
    pub search: String,
    #[serde(default)]
    pub config_detail: String,
}

fn default_search() -> String {
    "blur".to_string()
}

/// Resolve the effective `desc` for a publish request.
///
/// Upstream `updateConfigInfoAtomic` only updates `c_desc` when `desc != null`,
/// so an omitted `desc` must keep the existing description, while an explicit
/// empty string clears it.
async fn resolve_publish_desc(
    persistence: &dyn batata_persistence::traits::PersistenceService,
    data_id: &str,
    group: &str,
    namespace_id: &str,
    supplied: Option<&str>,
) -> String {
    match supplied {
        Some(desc) => desc.to_string(),
        None => persistence
            .config_find_one(data_id, group, namespace_id)
            .await
            .ok()
            .flatten()
            .map(|config| config.desc)
            .unwrap_or_default(),
    }
}

/// `PageForm` defaults from upstream (`pageNo = 1`, `pageSize = 100`).
/// Kept as signed integers so negative input reaches the explicit
/// `pageNo/pageSize should be positive integer` validation instead of an
/// extractor parse error.
fn default_page_no_i64() -> i64 {
    1
}

fn default_page_size_i64() -> i64 {
    100
}

/// Upstream `PageForm#validate` (Nacos 3.3.1 `core` module): both `pageNo`
/// and `pageSize` must be positive integers, reported as 400 20002.
fn validate_page_params(page_no: i64, page_size: i64) -> std::result::Result<(), HttpResponse> {
    if page_no < 1 {
        return Err(admin_param_validate(format!(
            "Required parameter 'pageNo' should be positive integer, current is {page_no}"
        )));
    }
    if page_size < 1 {
        return Err(admin_param_validate(format!(
            "Required parameter 'pageSize' should be positive integer, current is {page_size}"
        )));
    }
    Ok(())
}

/// GET /v3/admin/cs/config
///
/// Upstream `ConfigControllerV3#getConfig`: validates `groupName` then `dataId`,
/// 404s with `Config not exist, please publish Config first.`, decrypts content
/// and returns `ConfigDetailInfo`.
#[get("")]
async fn get_config(req: HttpRequest, data: web::Data<AppState>) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Read)
            .sign_type(SignType::Config)
            .api_type(ApiType::AdminApi)
            .build()
    );

    let params: AdminConfigQueryParam = match parse_admin_query(&req) {
        Ok(params) => params,
        Err(resp) => return resp,
    };
    let (data_id, group_name, namespace_id) = match params.require_data_group() {
        Ok(parts) => parts,
        Err(resp) => return resp,
    };

    let config = match data
        .persistence()
        .config_find_one(&data_id, &group_name, &namespace_id)
        .await
    {
        Ok(Some(config)) => config,
        Ok(None) => {
            return model::common::Result::<String>::http_not_found(
                &error::RESOURCE_NOT_FOUND,
                "Config not exist, please publish Config first.",
            );
        }
        Err(e) => return admin_server_error(e.to_string()),
    };

    let enc_svc = crate::service::encryption::get_encryption_provider(&data);
    let mut detail = ConfigDetailInfo::from(config);
    detail.content = enc_svc
        .decrypt_if_needed(&data_id, &detail.content, &detail.encrypted_data_key)
        .await;
    model::common::Result::<ConfigDetailInfo>::http_success(detail)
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

    // Upstream `ConfigControllerV3#list`: `configForm.blurSearchValidate()`
    // (empty groupName/dataId become empty search terms) then
    // `pageForm.validate()` (pageNo/pageSize must be positive).
    if let Err(resp) = validate_page_params(params.page_no, params.page_size) {
        return resp;
    }

    let mut namespace_id = params.config_form.namespace_id.clone();
    if namespace_id.is_empty() {
        namespace_id = DEFAULT_NAMESPACE_ID.to_string();
    }

    // Upstream `ConfigControllerV3#list` selects exact equality when
    // `search=accurate`, otherwise LIKE/blur search. Only blur mode strips '*'
    // (nacos maintainer-client wraps patterns with * for blur search).
    let accurate = params.search == "accurate";
    let (data_id, group_name) = if accurate {
        (
            params.config_form.data_id.clone(),
            params.config_form.group_name.clone(),
        )
    } else {
        (
            params.config_form.data_id.replace('*', ""),
            params.config_form.group_name.replace('*', ""),
        )
    };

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

    let page_no = params.page_no as u64;
    let page_size = params.page_size as u64;
    match data
        .persistence()
        .config_search_page(
            page_no,
            page_size,
            &namespace_id,
            &data_id,
            &group_name,
            &params.config_form.app_name,
            tags,
            types,
            &params.config_detail,
            accurate,
        )
        .await
    {
        Ok(page) => {
            let api_page = batata_api::Page::<ConfigBasicInfo>::new(
                page.total_count,
                page.page_number,
                page_size,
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
/// Upstream `ConfigControllerV3#publishConfig`. Accepts parameters from the
/// query string or a form body. When the `betaIps` header or a non-blank `tag`
/// parameter is present, publishes a beta/tag gray version with CAS/max-count
/// semantics matching `ConfigOperationService`.
#[post("")]
async fn create_config(
    req: HttpRequest,
    data: web::Data<AppState>,
    notifier: web::Data<Arc<ConfigChangeNotifier>>,
    body: web::Bytes,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Write)
            .sign_type(SignType::Config)
            .api_type(ApiType::AdminApi)
            .build()
    );

    let mut config_form: ConfigForm = match parse_admin_params(&req, &body) {
        Ok(form) => form,
        Err(resp) => return resp,
    };

    // ConfigFormV3#validateWithContent: groupName, dataId, content.
    if let Err(resp) = require_non_blank_param(Some(&config_form.group_name), "groupName") {
        return resp;
    }
    if let Err(resp) = require_non_blank_param(Some(&config_form.data_id), "dataId") {
        return resp;
    }
    if let Err(resp) = require_non_blank_param(Some(&config_form.content), "content") {
        return resp;
    }

    let max_content = data.configuration.max_content() as usize;
    if let Err(resp) = validate_core_config_params(
        max_content,
        &config_form.data_id,
        &config_form.group_name,
        &config_form.content,
    ) {
        return resp;
    }

    let tag_raw = config_form.tag.clone().unwrap_or_default();
    if let Err(resp) = validate_tag_v2(&tag_raw) {
        return resp;
    }

    config_form.namespace_id = normalize_namespace(&config_form.namespace_id);
    config_form.r#type = ConfigType::from_str(&config_form.r#type)
        .unwrap_or_default()
        .to_string();

    let src_user = resolve_src_user(&req, config_form.src_user.take());
    let src_ip = request_src_ip(&req);

    if let Err(resp) = validate_config_advance_info(
        &config_form.config_tags,
        config_form.desc.as_deref().unwrap_or(""),
        config_form.r#use.as_deref().unwrap_or(""),
        config_form.effect.as_deref().unwrap_or(""),
        &config_form.r#type,
        config_form.schema.as_deref().unwrap_or(""),
    ) {
        return resp;
    }

    let supplied_key = config_form.encrypted_data_key.clone().unwrap_or_default();
    let enc_svc = crate::service::encryption::get_encryption_provider(&data);
    let (content, encrypted_data_key) = if is_blank(&supplied_key) {
        enc_svc
            .encrypt_if_needed(&config_form.data_id, &config_form.content)
            .await
    } else {
        (config_form.content.clone(), supplied_key)
    };

    let beta_ips = req
        .headers()
        .get("betaIps")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let cas_md5 = cas_md5_header(&req);
    let max_gray_count = data.configuration.config_gray_max_version_count();
    let persistence = data.persistence();

    // beta publish (header betaIps)
    if !is_blank(&beta_ips) {
        let gray_name = crate::model::gray_rule::rule_type::BETA;
        let gray_rule = match build_gray_rule_json(
            crate::model::gray_rule::rule_type::BETA,
            crate::model::gray_rule::GRAY_RULE_VERSION,
            &beta_ips,
            crate::model::gray_rule::BetaGrayRule::PRIORITY,
        ) {
            Ok(json) => json,
            Err(resp) => return resp,
        };
        match gray_version_over_max_count(
            &data,
            &config_form.data_id,
            &config_form.group_name,
            &config_form.namespace_id,
            gray_name,
            max_gray_count,
        )
        .await
        {
            Ok(true) => {
                return admin_error(
                    StatusCode::BAD_REQUEST.as_u16(),
                    &error::CONFIG_GRAY_OVER_MAX_VERSION_COUNT,
                    format!("gray config version is over max count :{max_gray_count}"),
                );
            }
            Ok(false) => {}
            Err(resp) => return resp,
        }
        match persistence
            .config_create_or_update_gray(
                &config_form.data_id,
                &config_form.group_name,
                &config_form.namespace_id,
                &content,
                gray_name,
                &gray_rule,
                &src_user,
                &src_ip,
                &config_form.app_name,
                &encrypted_data_key,
                cas_md5.as_deref(),
            )
            .await
        {
            Ok(_) => {
                notifier.notify_change(
                    &config_form.namespace_id,
                    &config_form.group_name,
                    &config_form.data_id,
                );
                return model::common::Result::<bool>::http_success(true);
            }
            Err(e) if e.to_string().contains("CAS conflict") => {
                return admin_cas_conflict_message(true);
            }
            Err(e) => return admin_server_error(e.to_string()),
        }
    }

    // tag publish
    if !is_blank(&tag_raw) {
        let gray_name = format!("tag_{tag_raw}");
        let gray_rule = match build_gray_rule_json(
            crate::model::gray_rule::rule_type::TAG,
            crate::model::gray_rule::GRAY_RULE_VERSION,
            &tag_raw,
            crate::model::gray_rule::TagGrayRule::PRIORITY,
        ) {
            Ok(json) => json,
            Err(resp) => return resp,
        };
        match gray_version_over_max_count(
            &data,
            &config_form.data_id,
            &config_form.group_name,
            &config_form.namespace_id,
            &gray_name,
            max_gray_count,
        )
        .await
        {
            Ok(true) => {
                return admin_error(
                    StatusCode::BAD_REQUEST.as_u16(),
                    &error::CONFIG_GRAY_OVER_MAX_VERSION_COUNT,
                    format!("gray config version is over max count :{max_gray_count}"),
                );
            }
            Ok(false) => {}
            Err(resp) => return resp,
        }
        match persistence
            .config_create_or_update_gray(
                &config_form.data_id,
                &config_form.group_name,
                &config_form.namespace_id,
                &content,
                &gray_name,
                &gray_rule,
                &src_user,
                &src_ip,
                &config_form.app_name,
                &encrypted_data_key,
                cas_md5.as_deref(),
            )
            .await
        {
            Ok(_) => {
                notifier.notify_change(
                    &config_form.namespace_id,
                    &config_form.group_name,
                    &config_form.data_id,
                );
                return model::common::Result::<bool>::http_success(true);
            }
            Err(e) if e.to_string().contains("CAS conflict") => {
                return admin_cas_conflict_message(true);
            }
            Err(e) => return admin_server_error(e.to_string()),
        }
    }

    let change_message = match normalize_change_message(config_form.change_message.clone()) {
        Ok(message) => message,
        Err(message) => return admin_param_validate(message),
    };

    let desc = resolve_publish_desc(
        persistence,
        &config_form.data_id,
        &config_form.group_name,
        &config_form.namespace_id,
        config_form.desc.as_deref(),
    )
    .await;

    let result = persistence
        .config_create_or_update_with_change_message(
            &config_form.data_id,
            &config_form.group_name,
            &config_form.namespace_id,
            &content,
            &config_form.app_name,
            &src_user,
            &src_ip,
            &config_form.config_tags,
            &desc,
            config_form.r#use.as_deref().unwrap_or(""),
            config_form.effect.as_deref().unwrap_or(""),
            &config_form.r#type,
            config_form.schema.as_deref().unwrap_or(""),
            &encrypted_data_key,
            cas_md5.as_deref(),
            change_message.as_deref(),
        )
        .await;

    match result {
        Ok(_) => {
            notifier.notify_publish(
                &config_form.namespace_id,
                &config_form.group_name,
                &config_form.data_id,
                &config_form.config_tags,
            );
            model::common::Result::<bool>::http_success(true)
        }
        Err(e) if e.to_string().contains("CAS conflict") => admin_cas_conflict_message(false),
        Err(e) => admin_server_error(e.to_string()),
    }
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

    let src_user = resolve_src_user(&req, config_form.src_user.take());
    let src_ip = req
        .connection_info()
        .realip_remote_addr()
        .unwrap_or_default()
        .to_owned();

    let desc = resolve_publish_desc(
        data.persistence(),
        &config_form.data_id,
        &config_form.group_name,
        &config_form.namespace_id,
        config_form.desc.as_deref(),
    )
    .await;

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
            &desc,
            &config_form.r#use.unwrap_or_default(),
            &config_form.effect.unwrap_or_default(),
            &config_form.r#type,
            &config_form.schema.unwrap_or_default(),
            &config_form.encrypted_data_key.unwrap_or_default(),
            None,
            change_message.as_deref(),
        )
        .await;

    if let Err(e) = result {
        return admin_server_error(e.to_string());
    }

    notifier.notify_publish(
        &config_form.namespace_id,
        &config_form.group_name,
        &config_form.data_id,
        &config_form.config_tags,
    );

    model::common::Result::<bool>::http_success(true)
}

/// DELETE /v3/admin/cs/config
#[delete("")]
async fn delete_config(
    req: HttpRequest,
    data: web::Data<AppState>,
    notifier: web::Data<Arc<ConfigChangeNotifier>>,
    body: web::Bytes,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Write)
            .sign_type(SignType::Config)
            .api_type(ApiType::AdminApi)
            .build()
    );

    let params: DeleteConfigParam = match parse_admin_params(&req, &body) {
        Ok(params) => params,
        Err(resp) => return resp,
    };
    let (data_id, group_name, namespace_id, tag) = match params.validate() {
        Ok(parts) => parts,
        Err(resp) => return resp,
    };

    let client_ip = request_src_ip(&req);
    let src_user = request_src_user_from_identity(&req);

    // Upstream passes `tag` as the grayName argument to deleteConfig: a blank
    // tag removes the formal config, a non-blank tag removes the gray row
    // whose grayName equals the tag value.
    if let Err(e) = data
        .persistence()
        .config_delete(
            &data_id,
            &group_name,
            &namespace_id,
            &tag,
            &client_ip,
            &src_user,
        )
        .await
    {
        return admin_server_error(e.to_string());
    }

    // Notify long-polling HTTP listeners about config deletion
    notifier.notify_change(&namespace_id, &group_name, &data_id);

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

    let src_user = resolve_src_user(&req, params.src_user.clone());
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
    // Upstream `findAllConfigInfo4Export`: when `ids` is supplied, it takes
    // precedence over dataId/group/appName filters and only restricts by
    // namespaceId.
    let export_ids: Vec<i64> =
        parse_batch_delete_ids(&query_param_values(req.query_string(), "ids"));
    let storage_configs = if !export_ids.is_empty() {
        match persistence.config_find_by_ids(&export_ids).await {
            Ok(configs) => configs
                .into_iter()
                .filter(|config| config.tenant == namespace_id)
                .collect(),
            Err(e) => {
                return model::common::Result::<String>::http_response(
                    500,
                    error::SERVER_ERROR.code,
                    e.to_string(),
                    String::new(),
                );
            }
        }
    } else {
        match persistence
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

    let filename = format!("nacos_config_export_{}.zip", Utc::now().format_compact());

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
            format!("attachment;filename={}", filename),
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

    for (index, item) in items.iter().enumerate() {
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
                    result.fail_data.push(ImportFailItem {
                        data_id: item.data_id.clone(),
                        group: item.group.clone(),
                        reason: String::new(),
                    });
                    // Upstream ABORT records every subsequent item in skipData
                    // and increments skipCount.
                    for skipped in &items[(index + 1)..] {
                        result.skip_data.push(ImportFailItem {
                            data_id: skipped.data_id.clone(),
                            group: skipped.group.clone(),
                            reason: String::new(),
                        });
                        result.skip_count += 1;
                    }
                    return Ok(result);
                }
                SameConfigPolicy::Skip => {
                    result.skip_count += 1;
                    result.skip_data.push(ImportFailItem {
                        data_id: item.data_id.clone(),
                        group: item.group.clone(),
                        reason: String::new(),
                    });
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
                result.succ_count += 1;
            }
            Err(e) => {
                tracing::warn!(error = %e, data_id = %item.data_id, "Failed to import config");
                result.fail_data.push(ImportFailItem {
                    data_id: item.data_id.clone(),
                    group: item.group.clone(),
                    reason: String::new(),
                });
            }
        }
    }

    Ok(result)
}

// ============================================================================
// Config Beta / Gray Release Admin Endpoints
// ============================================================================

fn java_len(value: &str) -> usize {
    value.encode_utf16().count()
}

fn is_blank(value: &str) -> bool {
    value.trim().is_empty()
}

/// Java `String.split(",")` semantics (limit 0): trailing empty segments are
/// discarded, so `"a,b,"` has two elements rather than three.
fn java_split_comma(value: &str) -> Vec<&str> {
    let mut parts: Vec<&str> = value.split(',').collect();
    while parts.last().is_some_and(|part| part.is_empty()) {
        parts.pop();
    }
    parts
}

fn normalize_namespace(raw: &str) -> String {
    if is_blank(raw) {
        DEFAULT_NAMESPACE_ID.to_string()
    } else {
        raw.trim().to_string()
    }
}

fn admin_error(
    status: u16,
    code: &batata_common::error::ErrorCode,
    detail: impl Into<String>,
) -> HttpResponse {
    model::common::Result::<String>::http_response(
        status,
        code.code,
        code.message.to_string(),
        detail.into(),
    )
}

fn admin_param_missing(name: &str) -> HttpResponse {
    admin_error(
        StatusCode::BAD_REQUEST.as_u16(),
        &error::PARAMETER_MISSING,
        format!("Required parameter '{name}' type String is not present"),
    )
}

fn admin_param_validate(detail: impl Into<String>) -> HttpResponse {
    admin_error(
        StatusCode::BAD_REQUEST.as_u16(),
        &error::PARAMETER_VALIDATE_ERROR,
        detail,
    )
}

fn admin_server_error(detail: impl Into<String>) -> HttpResponse {
    admin_error(
        StatusCode::INTERNAL_SERVER_ERROR.as_u16(),
        &error::SERVER_ERROR,
        detail,
    )
}

fn admin_cas_conflict_message(gray: bool) -> HttpResponse {
    let detail = if gray {
        "Cas publish gray config fail, server md5 may have changed."
    } else {
        "Cas publish fail, server md5 may have changed."
    };
    admin_error(
        StatusCode::INTERNAL_SERVER_ERROR.as_u16(),
        &error::RESOURCE_CONFLICT,
        detail,
    )
}

/// Parse parameters from both the query string and an
/// `application/x-www-form-urlencoded` body, mirroring Spring MVC POJO binding
/// used by upstream `ConfigControllerV3` (its OpenAPI tests POST query params
/// while SDKs POST form bodies).
fn parse_admin_params<T: DeserializeOwned>(
    req: &HttpRequest,
    body: &[u8],
) -> std::result::Result<T, HttpResponse> {
    use actix_web::http::header::CONTENT_TYPE;
    let content_type = req
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let mut encoded = req.query_string().to_string();
    let append_body = content_type.starts_with("application/x-www-form-urlencoded")
        || (content_type.is_empty() && !body.is_empty() && body.contains(&b'='));
    if append_body && !body.is_empty() {
        let text = String::from_utf8_lossy(body);
        if !text.trim().is_empty() {
            if !encoded.is_empty() {
                encoded.push('&');
            }
            encoded.push_str(&text);
        }
    }
    serde_urlencoded::from_str::<T>(&encoded)
        .map_err(|e| admin_param_validate(format!("invalid request parameter: {e}")))
}

fn parse_admin_query<T: DeserializeOwned>(
    req: &HttpRequest,
) -> std::result::Result<T, HttpResponse> {
    serde_urlencoded::from_str::<T>(req.query_string())
        .map_err(|e| admin_param_validate(format!("invalid request parameter: {e}")))
}

fn require_non_blank_param(
    value: Option<&str>,
    name: &str,
) -> std::result::Result<String, HttpResponse> {
    match value {
        Some(v) if !is_blank(v) => Ok(v.to_string()),
        _ => Err(admin_param_missing(name)),
    }
}

fn validate_gray_name_controller(raw: &str) -> std::result::Result<(), HttpResponse> {
    if is_blank(raw) {
        return Err(admin_param_missing("grayName"));
    }
    if !is_valid(raw.trim()) {
        return Err(admin_param_validate(format!("invalid grayName : {raw}")));
    }
    Ok(())
}

fn gray_filename_len(gray_name: &str) -> usize {
    if cfg!(windows) {
        let mut len = 0usize;
        for ch in gray_name.chars() {
            len += match ch {
                '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => 4,
                _ => ch.len_utf16(),
            };
        }
        len
    } else if cfg!(target_os = "macos") {
        gray_name.chars().count()
    } else {
        gray_name.len()
    }
}

fn validate_gray_name_v2(raw: &str) -> std::result::Result<(), HttpResponse> {
    validate_gray_name_controller(raw)?;
    if java_len(raw) > 128 {
        return Err(admin_param_validate("too long grayName, over 128"));
    }
    if gray_filename_len(raw) > 255 {
        return Err(admin_param_validate(
            "too long grayName after path encoding, over 255",
        ));
    }
    Ok(())
}

fn validate_tag_v2(tag: &str) -> std::result::Result<(), HttpResponse> {
    if !is_blank(tag) {
        if !is_valid(tag.trim()) {
            return Err(admin_param_validate(format!("invalid tag : {tag}")));
        }
        if java_len(tag) > 16 {
            return Err(admin_param_validate("too long tag, over 16"));
        }
    }
    Ok(())
}

fn validate_core_config_params(
    max_content: usize,
    data_id: &str,
    group: &str,
    content: &str,
) -> std::result::Result<(), HttpResponse> {
    if is_blank(data_id) || !is_valid(data_id.trim()) {
        return Err(admin_param_validate(format!("invalid dataId : {data_id}")));
    }
    if is_blank(group) || !is_valid(group) {
        return Err(admin_param_validate(format!("invalid group : {group}")));
    }
    if is_blank(content) {
        return Err(admin_param_validate(format!(
            "content is blank : {content}"
        )));
    }
    if java_len(content) > max_content {
        return Err(admin_param_validate(format!(
            "invalid content, over {max_content}"
        )));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn validate_config_advance_info(
    config_tags: &str,
    desc: &str,
    r#use: &str,
    effect: &str,
    r#type: &str,
    schema: &str,
) -> std::result::Result<(), HttpResponse> {
    if !config_tags.is_empty() {
        let tags = java_split_comma(config_tags);
        if tags.len() > 5 {
            return Err(admin_param_validate("too much config_tags, over 5"));
        }
        for tag in tags {
            if java_len(tag) > 64 {
                return Err(admin_param_validate("too long tag, over 64"));
            }
        }
    }
    if java_len(desc) > 128 {
        return Err(admin_param_validate("too long desc, over 128"));
    }
    if java_len(r#use) > 32 {
        return Err(admin_param_validate("too long use, over 32"));
    }
    if java_len(effect) > 32 {
        return Err(admin_param_validate("too long effect, over 32"));
    }
    if java_len(r#type) > 32 {
        return Err(admin_param_validate("too long type, over 32"));
    }
    if java_len(schema) > 32768 {
        return Err(admin_param_validate("too long schema, over 32768"));
    }
    Ok(())
}

fn build_gray_rule_json(
    gray_type: &str,
    gray_version: &str,
    gray_rule_exp: &str,
    gray_priority: i32,
) -> std::result::Result<String, HttpResponse> {
    let info = crate::model::gray_rule::GrayRulePersistInfo {
        rule_type: gray_type.to_string(),
        version: gray_version.to_string(),
        expr: gray_rule_exp.to_string(),
        priority: gray_priority,
    };
    match crate::model::gray_rule::validate_gray_rule_info(&info) {
        Ok(_) => info
            .to_json()
            .map_err(|e| admin_server_error(e.to_string())),
        Err(crate::model::gray_rule::GrayRuleValidationError::UnknownTypeOrVersion) => {
            Err(admin_error(
                StatusCode::BAD_REQUEST.as_u16(),
                &error::CONFIG_GRAY_VERSION_INVALID,
                error::CONFIG_GRAY_VERSION_INVALID.message,
            ))
        }
        Err(crate::model::gray_rule::GrayRuleValidationError::InvalidFormat) => Err(admin_error(
            StatusCode::BAD_REQUEST.as_u16(),
            &error::CONFIG_GRAY_RULE_FORMAT_INVALID,
            error::CONFIG_GRAY_RULE_FORMAT_INVALID.message,
        )),
    }
}

async fn gray_version_over_max_count(
    data: &AppState,
    data_id: &str,
    group: &str,
    namespace_id: &str,
    gray_name: &str,
    max_gray_count: usize,
) -> std::result::Result<bool, HttpResponse> {
    match data
        .persistence()
        .config_find_all_grays(data_id, group, namespace_id)
        .await
    {
        Ok(grays) => {
            Ok(!grays.iter().any(|g| g.gray_name == gray_name) && grays.len() >= max_gray_count)
        }
        Err(e) => Err(admin_server_error(e.to_string())),
    }
}

fn cas_md5_header(req: &HttpRequest) -> Option<String> {
    req.headers()
        .get("casMd5")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string)
}

fn request_src_user_from_identity(req: &HttpRequest) -> String {
    req.extensions()
        .get::<IdentityContext>()
        .map(|ctx| ctx.username.clone())
        .unwrap_or_default()
}

/// Resolve `srcUser` with upstream `StringUtils.isBlank` semantics: a blank
/// explicit value falls back to the authenticated identity (Nacos
/// `ConfigControllerV3#publishConfig` / `#publishGray`).
fn resolve_src_user(req: &HttpRequest, supplied: Option<String>) -> String {
    match supplied {
        Some(value) if !is_blank(&value) => value,
        _ => request_src_user_from_identity(req),
    }
}

fn request_src_ip(req: &HttpRequest) -> String {
    req.connection_info()
        .realip_remote_addr()
        .unwrap_or_default()
        .to_owned()
}

async fn decrypt_gray_for_response(
    data: &AppState,
    mut gray: ConfigGrayStorageData,
) -> ConfigGrayStorageData {
    let enc_svc = crate::service::encryption::get_encryption_provider(data);
    gray.content = enc_svc
        .decrypt_if_needed(&gray.data_id, &gray.content, &gray.encrypted_data_key)
        .await;
    gray
}

/// Query parameters shared by v3 config admin endpoints.
///
/// Fields are optional so that missing required parameters produce the
/// upstream JSON `PARAMETER_MISSING` response instead of an extractor-level
/// plain-text 400.
#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct AdminConfigQueryParam {
    pub data_id: Option<String>,
    pub group_name: Option<String>,
    pub namespace_id: Option<String>,
    pub gray_name: Option<String>,
}

impl AdminConfigQueryParam {
    /// `ConfigFormV3#validate`: groupName blank is checked first, then dataId.
    fn require_data_group(&self) -> std::result::Result<(String, String, String), HttpResponse> {
        let group = require_non_blank_param(self.group_name.as_deref(), "groupName")?;
        let data_id = require_non_blank_param(self.data_id.as_deref(), "dataId")?;
        let namespace_id = normalize_namespace(self.namespace_id.as_deref().unwrap_or_default());
        Ok((data_id, group, namespace_id))
    }
}

/// Parameters for `DELETE /v3/admin/cs/config` (`ConfigFormV3` binding).
#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct DeleteConfigParam {
    pub data_id: Option<String>,
    pub group_name: Option<String>,
    pub namespace_id: Option<String>,
    pub tag: Option<String>,
}

impl DeleteConfigParam {
    /// Upstream `ConfigControllerV3#deleteConfig`: `ConfigFormV3.validate`
    /// (groupName then dataId) followed by `ParamUtils.checkParamV2(tag)`.
    fn validate(&self) -> std::result::Result<(String, String, String, String), HttpResponse> {
        let group = require_non_blank_param(self.group_name.as_deref(), "groupName")?;
        let data_id = require_non_blank_param(self.data_id.as_deref(), "dataId")?;
        let tag = self.tag.clone().unwrap_or_default();
        validate_tag_v2(&tag)?;
        let namespace_id = normalize_namespace(self.namespace_id.as_deref().unwrap_or_default());
        Ok((data_id, group, namespace_id, tag))
    }
}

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
                id: gray.stable_id(),
                namespace_id: gray.tenant.clone(),
                group_name: gray.group.clone(),
                data_id: gray.data_id.clone(),
                md5: gray.md5.clone(),
                r#type: String::new(),
                app_name: gray.app_name.clone(),
                // Upstream ConfigInfoGrayWrapperRowMapper leaves createTime
                // unset (0) and never maps src_ip into createIp (null).
                create_time: 0,
                modify_time: gray.modified_time,
                desc: String::new(),
                config_tags: String::new(),
            },
            content: gray.content.clone(),
            encrypted_data_key: gray.encrypted_data_key.clone(),
            create_user: gray.src_user.clone(),
            create_ip: String::new(),
            // config_info_gray has no schema column; upstream leaves it null
            // (Jackson default inclusion emits an explicit JSON null).
            schema: String::new(),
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

    let namespace_id = normalize_namespace(&params.namespace_id);

    match data
        .persistence()
        .config_find_all_grays(&params.data_id, &params.group_name, &namespace_id)
        .await
    {
        Ok(grays) => {
            let items: Vec<ConfigGrayInfo> = grays.iter().map(to_config_gray_info).collect();
            model::common::Result::<Vec<ConfigGrayInfo>>::http_success(items)
        }
        Err(e) => admin_server_error(e.to_string()),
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

    let namespace_id = normalize_namespace(&params.namespace_id);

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
            Err(e) => return admin_server_error(e.to_string()),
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
    body: web::Bytes,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Read)
            .sign_type(SignType::Config)
            .api_type(ApiType::AdminApi)
            .build()
    );

    let params: AdminConfigQueryParam = match parse_admin_params(&req, &body) {
        Ok(params) => params,
        Err(resp) => return resp,
    };
    let (data_id, group_name, namespace_id) = match params.require_data_group() {
        Ok(parts) => parts,
        Err(resp) => return resp,
    };

    let gray = match data
        .persistence()
        .config_find_gray_by_name(&data_id, &group_name, &namespace_id, "beta")
        .await
    {
        Ok(Some(gray)) => decrypt_gray_for_response(&data, gray).await,
        Ok(None) => {
            return model::common::Result::<String>::http_not_found(
                &error::RESOURCE_NOT_FOUND,
                "Config is not in beta.",
            );
        }
        Err(e) => return admin_server_error(e.to_string()),
    };

    model::common::Result::<ConfigGrayInfo>::http_success(to_config_gray_info(&gray))
}

/// GET /v3/admin/cs/config/gray?grayName=...
///
/// Upstream `ConfigControllerV3#queryGray`; exact lookup by `grayName`.
#[get("gray")]
async fn get_gray_config(
    req: HttpRequest,
    data: web::Data<AppState>,
    body: web::Bytes,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Read)
            .sign_type(SignType::Config)
            .api_type(ApiType::AdminApi)
            .build()
    );

    let params: AdminConfigQueryParam = match parse_admin_params(&req, &body) {
        Ok(params) => params,
        Err(resp) => return resp,
    };
    let (data_id, group_name, namespace_id) = match params.require_data_group() {
        Ok(parts) => parts,
        Err(resp) => return resp,
    };
    let gray_name = match require_non_blank_param(params.gray_name.as_deref(), "grayName") {
        Ok(name) => name,
        Err(resp) => return resp,
    };
    if let Err(resp) = validate_gray_name_controller(&gray_name) {
        return resp;
    }
    // Upstream validates `grayName.trim()` but looks up the raw value.
    let gray = match data
        .persistence()
        .config_find_gray_by_name(&data_id, &group_name, &namespace_id, &gray_name)
        .await
    {
        Ok(Some(gray)) => decrypt_gray_for_response(&data, gray).await,
        Ok(None) => {
            return model::common::Result::<String>::http_not_found(
                &error::RESOURCE_NOT_FOUND,
                "Config gray version not found.",
            );
        }
        Err(e) => return admin_server_error(e.to_string()),
    };

    model::common::Result::<ConfigGrayInfo>::http_success(to_config_gray_info(&gray))
}

/// GET /v3/admin/cs/config/gray/info
///
/// Batata extension: query a gray config row without naming the gray version.
/// Route is non-conflicting with upstream `/gray`.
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

    let namespace_id = normalize_namespace(&params.namespace_id);

    let result = match data
        .persistence()
        .config_find_gray_one(&params.data_id, &params.group_name, &namespace_id)
        .await
    {
        Ok(Some(gray)) => {
            let gray = decrypt_gray_for_response(&data, gray).await;
            Some(to_config_gray_info(&gray))
        }
        Ok(None) => None,
        Err(e) => return admin_server_error(e.to_string()),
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
/// exists.
fn gray_query_response(
    result: Option<ConfigGrayInfo>,
    kind: &str,
    _data_id: &str,
    _group: &str,
    _namespace_id: &str,
) -> HttpResponse {
    match result {
        Some(gray) => model::common::Result::<ConfigGrayInfo>::http_success(gray),
        None => {
            let detail = if kind == "beta" {
                "Config is not in beta."
            } else {
                "Config gray version not found."
            };
            model::common::Result::<String>::http_not_found(&error::RESOURCE_NOT_FOUND, detail)
        }
    }
}

/// POST /v3/admin/cs/config/beta
///
/// Batata extension: publish beta gray with `betaIps` form field.
#[post("beta")]
async fn publish_beta_config(
    req: HttpRequest,
    data: web::Data<AppState>,
    notifier: web::Data<Arc<ConfigChangeNotifier>>,
    body: web::Bytes,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Write)
            .sign_type(SignType::Config)
            .api_type(ApiType::AdminApi)
            .build()
    );

    let form: BetaPublishForm = match parse_admin_params(&req, &body) {
        Ok(form) => form,
        Err(resp) => return resp,
    };

    if form.data_id.is_empty() || form.content.is_empty() {
        return model::common::Result::<String>::http_response(
            StatusCode::BAD_REQUEST.as_u16(),
            error::PARAMETER_MISSING.code,
            error::PARAMETER_MISSING.message.to_string(),
            "Required parameters 'dataId' and 'content' must be present",
        );
    }

    let namespace_id = normalize_namespace(&form.namespace_id);
    let group_name = if form.group_name.is_empty() {
        "DEFAULT_GROUP".to_string()
    } else {
        form.group_name.clone()
    };

    let src_user = resolve_src_user(&req, Some(form.src_user.clone()));
    let src_ip = request_src_ip(&req);

    let max_gray_count = data.configuration.config_gray_max_version_count();
    match gray_version_over_max_count(
        &data,
        &form.data_id,
        &group_name,
        &namespace_id,
        "beta",
        max_gray_count,
    )
    .await
    {
        Ok(true) => {
            return admin_error(
                StatusCode::BAD_REQUEST.as_u16(),
                &error::CONFIG_GRAY_OVER_MAX_VERSION_COUNT,
                format!("gray config version is over max count :{max_gray_count}"),
            );
        }
        Ok(false) => {}
        Err(resp) => return resp,
    }

    let gray_rule = match build_gray_rule_json(
        crate::model::gray_rule::rule_type::BETA,
        crate::model::gray_rule::GRAY_RULE_VERSION,
        &form.beta_ips,
        crate::model::gray_rule::BetaGrayRule::PRIORITY,
    ) {
        Ok(json) => json,
        Err(resp) => return resp,
    };

    let enc_svc = crate::service::encryption::get_encryption_provider(&data);
    let (enc_content, enc_key) = if form.encrypted_data_key.is_empty() {
        enc_svc
            .encrypt_if_needed(&form.data_id, &form.content)
            .await
    } else {
        (form.content.clone(), form.encrypted_data_key.clone())
    };
    let cas_md5 = cas_md5_header(&req);

    match data
        .persistence()
        .config_create_or_update_gray(
            &form.data_id,
            &group_name,
            &namespace_id,
            &enc_content,
            "beta",
            &gray_rule,
            &src_user,
            &src_ip,
            &form.app_name,
            &enc_key,
            cas_md5.as_deref(),
        )
        .await
    {
        Ok(_) => {
            notifier.notify_change(&namespace_id, &group_name, &form.data_id);
            model::common::Result::<bool>::http_success(true)
        }
        Err(e) if e.to_string().contains("CAS conflict") => admin_cas_conflict_message(true),
        Err(e) => admin_server_error(e.to_string()),
    }
}

/// DELETE /v3/admin/cs/config/beta
#[delete("beta")]
async fn stop_beta_config(
    req: HttpRequest,
    data: web::Data<AppState>,
    notifier: web::Data<Arc<ConfigChangeNotifier>>,
    body: web::Bytes,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Write)
            .sign_type(SignType::Config)
            .api_type(ApiType::AdminApi)
            .build()
    );

    let params: AdminConfigQueryParam = match parse_admin_params(&req, &body) {
        Ok(params) => params,
        Err(resp) => return resp,
    };
    let (data_id, group_name, namespace_id) = match params.require_data_group() {
        Ok(parts) => parts,
        Err(resp) => return resp,
    };

    let client_ip = request_src_ip(&req);
    let src_user = request_src_user_from_identity(&req);

    if let Err(e) = data
        .persistence()
        .config_delete_gray(
            &data_id,
            &group_name,
            &namespace_id,
            "beta",
            &client_ip,
            &src_user,
        )
        .await
    {
        return admin_server_error(e.to_string());
    }
    notifier.notify_change(&namespace_id, &group_name, &data_id);

    model::common::Result::<bool>::http_success(true)
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct GrayPublishForm {
    pub data_id: String,
    pub group_name: String,
    pub namespace_id: String,
    pub content: String,
    pub tag: String,
    pub app_name: String,
    pub src_user: String,
    pub config_tags: String,
    pub desc: String,
    pub r#use: String,
    pub effect: String,
    pub r#type: String,
    pub schema: String,
    pub encrypted_data_key: String,
    /// Upstream `/gray` fields: `grayName`, `grayRuleExp`, `grayVersion`,
    /// `grayPriority`, and request params `grayType` (default `tagv2`) /
    /// `grayMatchRuleExp` (overrides `grayRuleExp` when non-blank).
    pub gray_name: String,
    pub gray_rule_exp: String,
    pub gray_version: String,
    pub gray_priority: i32,
    pub gray_type: String,
    pub gray_match_rule_exp: String,
    /// Batata extension fields accepted only when no upstream gray fields are
    /// supplied (documented allow-list extension).
    pub beta_ips: String,
    pub percentage: Option<u8>,
    pub ip_range: String,
}

#[allow(clippy::too_many_arguments)]
fn validate_gray_publish_request(
    form: &GrayPublishForm,
    max_content: usize,
) -> std::result::Result<(String, String, String), HttpResponse> {
    // ConfigFormV3#validateWithContent: groupName -> dataId -> content.
    let group_name = require_non_blank_param(Some(&form.group_name), "groupName")?;
    let data_id = require_non_blank_param(Some(&form.data_id), "dataId")?;
    let content = require_non_blank_param(Some(&form.content), "content")?;

    // validateGrayForm: grayName, grayRuleExp, grayVersion.
    validate_gray_name_controller(&form.gray_name)?;
    let rule_exp = if !is_blank(&form.gray_match_rule_exp) {
        form.gray_match_rule_exp.as_str()
    } else {
        form.gray_rule_exp.as_str()
    };
    if is_blank(rule_exp) {
        return Err(admin_param_missing("grayRuleExp"));
    }
    if is_blank(&form.gray_version) {
        return Err(admin_param_missing("grayVersion"));
    }

    // ParamUtils.checkParam(dataId, group, "datumId", content)
    validate_core_config_params(max_content, &data_id, &group_name, &content)?;

    // ParamUtils.checkGrayNameV2 + checkParam(configAdvanceInfo)
    validate_gray_name_v2(&form.gray_name)?;
    validate_config_advance_info(
        &form.config_tags,
        &form.desc,
        &form.r#use,
        &form.effect,
        &form.r#type,
        &form.schema,
    )?;
    Ok((group_name, data_id, content))
}

/// POST /v3/admin/cs/config/gray
///
/// Upstream Nacos 3.3.1 `ConfigControllerV3#publishGray`. When no upstream gray
/// fields are present the legacy Batata extension fields (`betaIps`, `tag`,
/// `percentage`, `ipRange`) keep working on this same path without changing
/// upstream request semantics.
#[post("gray")]
async fn publish_gray_config(
    req: HttpRequest,
    data: web::Data<AppState>,
    notifier: web::Data<Arc<ConfigChangeNotifier>>,
    body: web::Bytes,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Write)
            .sign_type(SignType::Config)
            .api_type(ApiType::AdminApi)
            .build()
    );

    let form: GrayPublishForm = match parse_admin_params(&req, &body) {
        Ok(form) => form,
        Err(resp) => return resp,
    };

    let uses_upstream_fields = !is_blank(&form.gray_name)
        || !form.gray_rule_exp.is_empty()
        || !form.gray_match_rule_exp.is_empty()
        || !form.gray_version.is_empty()
        || !form.gray_type.is_empty();
    let uses_extension_fields = !is_blank(&form.beta_ips)
        || !is_blank(&form.tag)
        || form.percentage.is_some()
        || !is_blank(&form.ip_range);

    if !uses_upstream_fields && uses_extension_fields {
        return publish_gray_config_extension(req, data, notifier, form).await;
    }

    let max_content = data.configuration.max_content() as usize;
    let (group_name, data_id, content) = match validate_gray_publish_request(&form, max_content) {
        Ok(parts) => parts,
        Err(resp) => return resp,
    };
    let namespace_id = normalize_namespace(&form.namespace_id);
    let gray_type = if form.gray_type.trim().is_empty() {
        crate::model::gray_rule::rule_type::TAG_V2
    } else {
        form.gray_type.as_str()
    };
    let rule_exp = if !is_blank(&form.gray_match_rule_exp) {
        form.gray_match_rule_exp.as_str()
    } else {
        form.gray_rule_exp.as_str()
    };
    let gray_rule_json = match build_gray_rule_json(
        gray_type,
        form.gray_version.as_str(),
        rule_exp,
        form.gray_priority,
    ) {
        Ok(json) => json,
        Err(resp) => return resp,
    };

    let gray_name = form.gray_name.clone();
    let max_gray_count = data.configuration.config_gray_max_version_count();
    match gray_version_over_max_count(
        &data,
        &data_id,
        &group_name,
        &namespace_id,
        &gray_name,
        max_gray_count,
    )
    .await
    {
        Ok(true) => {
            return admin_error(
                StatusCode::BAD_REQUEST.as_u16(),
                &error::CONFIG_GRAY_OVER_MAX_VERSION_COUNT,
                format!("gray config version is over max count :{max_gray_count}"),
            );
        }
        Ok(false) => {}
        Err(resp) => return resp,
    }

    let src_user = resolve_src_user(&req, Some(form.src_user.clone()));
    let src_ip = request_src_ip(&req);
    let enc_svc = crate::service::encryption::get_encryption_provider(&data);
    let (enc_content, enc_key) = if form.encrypted_data_key.trim().is_empty() {
        enc_svc.encrypt_if_needed(&data_id, &content).await
    } else {
        (content.clone(), form.encrypted_data_key.clone())
    };
    let cas_md5 = cas_md5_header(&req);

    match data
        .persistence()
        .config_create_or_update_gray(
            &data_id,
            &group_name,
            &namespace_id,
            &enc_content,
            &gray_name,
            &gray_rule_json,
            &src_user,
            &src_ip,
            &form.app_name,
            &enc_key,
            cas_md5.as_deref(),
        )
        .await
    {
        Ok(_) => {
            notifier.notify_change(&namespace_id, &group_name, &data_id);
            model::common::Result::<bool>::http_success(true)
        }
        Err(e) if e.to_string().contains("CAS conflict") => admin_cas_conflict_message(true),
        Err(e) => admin_server_error(e.to_string()),
    }
}

/// Batata extension path for `POST /v3/admin/cs/config/gray`: tests and
/// batata-client expose beta/tag/percentage/ipRange through this endpoint when
/// no upstream gray fields are supplied.
async fn publish_gray_config_extension(
    req: HttpRequest,
    data: web::Data<AppState>,
    notifier: web::Data<Arc<ConfigChangeNotifier>>,
    form: GrayPublishForm,
) -> HttpResponse {
    if form.data_id.is_empty() || form.content.is_empty() {
        return model::common::Result::<String>::http_response(
            StatusCode::BAD_REQUEST.as_u16(),
            error::PARAMETER_MISSING.code,
            error::PARAMETER_MISSING.message.to_string(),
            "Required parameters 'dataId' and 'content' must be present",
        );
    }

    let namespace_id = normalize_namespace(&form.namespace_id);
    let group_name = if form.group_name.is_empty() {
        "DEFAULT_GROUP".to_string()
    } else {
        form.group_name.clone()
    };
    let src_user = resolve_src_user(&req, Some(form.src_user.clone()));
    let src_ip = request_src_ip(&req);

    let (gray_name, gray_type, rule_exp, priority) = if !form.beta_ips.is_empty() {
        (
            "beta".to_string(),
            crate::model::gray_rule::rule_type::BETA.to_string(),
            form.beta_ips.clone(),
            crate::model::gray_rule::BetaGrayRule::PRIORITY,
        )
    } else if !form.tag.is_empty() {
        (
            format!("tag_{}", form.tag),
            crate::model::gray_rule::rule_type::TAG.to_string(),
            form.tag.clone(),
            crate::model::gray_rule::TagGrayRule::PRIORITY,
        )
    } else if let Some(pct) = form.percentage {
        if pct > 100 {
            return model::common::Result::<String>::http_response(
                StatusCode::BAD_REQUEST.as_u16(),
                error::PARAMETER_MISSING.code,
                error::PARAMETER_MISSING.message.to_string(),
                "Parameter 'percentage' must be between 0 and 100",
            );
        }
        (
            format!("percentage_{pct}"),
            crate::model::gray_rule::rule_type::PERCENTAGE.to_string(),
            pct.to_string(),
            crate::model::gray_rule::PercentageGrayRule::PRIORITY,
        )
    } else if !form.ip_range.is_empty() {
        (
            "ip_range".to_string(),
            crate::model::gray_rule::rule_type::IP_RANGE.to_string(),
            form.ip_range.clone(),
            crate::model::gray_rule::IpRangeGrayRule::PRIORITY,
        )
    } else {
        return model::common::Result::<String>::http_response(
            StatusCode::BAD_REQUEST.as_u16(),
            error::PARAMETER_MISSING.code,
            error::PARAMETER_MISSING.message.to_string(),
            "One of 'betaIps', 'tag', 'percentage', or 'ipRange' must be provided",
        );
    };

    let gray_rule_json = match build_gray_rule_json(
        &gray_type,
        crate::model::gray_rule::GRAY_RULE_VERSION,
        &rule_exp,
        priority,
    ) {
        Ok(json) => json,
        Err(resp) => return resp,
    };

    let max_gray_count = data.configuration.config_gray_max_version_count();
    match gray_version_over_max_count(
        &data,
        &form.data_id,
        &group_name,
        &namespace_id,
        &gray_name,
        max_gray_count,
    )
    .await
    {
        Ok(true) => {
            return admin_error(
                StatusCode::BAD_REQUEST.as_u16(),
                &error::CONFIG_GRAY_OVER_MAX_VERSION_COUNT,
                format!("gray config version is over max count :{max_gray_count}"),
            );
        }
        Ok(false) => {}
        Err(resp) => return resp,
    }

    let enc_svc = crate::service::encryption::get_encryption_provider(&data);
    let (enc_content, enc_key) = if form.encrypted_data_key.is_empty() {
        enc_svc
            .encrypt_if_needed(&form.data_id, &form.content)
            .await
    } else {
        (form.content.clone(), form.encrypted_data_key.clone())
    };
    let cas_md5 = cas_md5_header(&req);

    match data
        .persistence()
        .config_create_or_update_gray(
            &form.data_id,
            &group_name,
            &namespace_id,
            &enc_content,
            &gray_name,
            &gray_rule_json,
            &src_user,
            &src_ip,
            &form.app_name,
            &enc_key,
            cas_md5.as_deref(),
        )
        .await
    {
        Ok(_) => {
            notifier.notify_change(&namespace_id, &group_name, &form.data_id);
            model::common::Result::<bool>::http_success(true)
        }
        Err(e) if e.to_string().contains("CAS conflict") => admin_cas_conflict_message(true),
        Err(e) => admin_server_error(e.to_string()),
    }
}

/// DELETE /v3/admin/cs/config/gray?grayName=...
#[delete("gray")]
async fn stop_gray_config(
    req: HttpRequest,
    data: web::Data<AppState>,
    notifier: web::Data<Arc<ConfigChangeNotifier>>,
    body: web::Bytes,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Write)
            .sign_type(SignType::Config)
            .api_type(ApiType::AdminApi)
            .build()
    );

    let params: AdminConfigQueryParam = match parse_admin_params(&req, &body) {
        Ok(params) => params,
        Err(resp) => return resp,
    };
    let (data_id, group_name, namespace_id) = match params.require_data_group() {
        Ok(parts) => parts,
        Err(resp) => return resp,
    };
    let gray_name = match require_non_blank_param(params.gray_name.as_deref(), "grayName") {
        Ok(name) => name,
        Err(resp) => return resp,
    };
    if let Err(resp) = validate_gray_name_controller(&gray_name) {
        return resp;
    }
    // Upstream validates `grayName.trim()` but deletes the raw value.

    let client_ip = request_src_ip(&req);
    let src_user = request_src_user_from_identity(&req);

    if let Err(e) = data
        .persistence()
        .config_delete_gray(
            &data_id,
            &group_name,
            &namespace_id,
            &gray_name,
            &client_ip,
            &src_user,
        )
        .await
    {
        return admin_server_error(e.to_string());
    }
    notifier.notify_change(&namespace_id, &group_name, &data_id);

    model::common::Result::<bool>::http_success(true)
}

/// Collect all occurrences of a query parameter (upstream Spring `List<Long>`
/// accepts both `ids=1,2` and repeated `ids=1&ids=2`).
fn query_param_values(query: &str, key: &str) -> Vec<String> {
    url::form_urlencoded::parse(query.as_bytes())
        .filter(|(name, _)| name == key)
        .map(|(_, value)| value.into_owned())
        .collect()
}

/// First occurrence of a query parameter.
fn query_param_single(query: &str, key: &str) -> Option<String> {
    query_param_values(query, key).into_iter().next()
}

fn parse_batch_delete_ids(values: &[String]) -> Vec<i64> {
    // Upstream uses repeated `ids` or comma-separated `ids`; the Batata Rust
    // maintainer client historically sent a JSON array `ids=[1,2]`. Accept all
    // three forms so SDK clients keep working on the upstream-aligned route.
    if values.len() == 1 {
        let raw = values[0].trim();
        if raw.starts_with('[') && raw.ends_with(']') {
            if let Ok(parsed) = serde_json::from_str::<Vec<i64>>(raw) {
                return parsed;
            }
        }
    }
    values
        .iter()
        .flat_map(|value| value.split(','))
        .filter_map(|s| s.trim().trim_matches(['[', ']']).parse::<i64>().ok())
        .collect()
}

/// DELETE /v3/admin/cs/config/batch
#[delete("batch")]
async fn batch_delete_config(
    req: HttpRequest,
    data: web::Data<AppState>,
    notifier: web::Data<Arc<ConfigChangeNotifier>>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Write)
            .sign_type(SignType::Config)
            .api_type(ApiType::AdminApi)
            .build()
    );

    let ids = parse_batch_delete_ids(&query_param_values(req.query_string(), "ids"));

    if ids.is_empty() {
        return model::common::Result::<String>::http_response(
            StatusCode::BAD_REQUEST.as_u16(),
            error::PARAMETER_MISSING.code,
            error::PARAMETER_MISSING.message.to_string(),
            "Required parameter 'ids' is missing or invalid",
        );
    }

    let namespace_id = normalize_namespace(
        query_param_single(req.query_string(), "namespaceId")
            .as_deref()
            .unwrap_or(""),
    );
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

    let persistence = data.persistence();
    // Upstream `ConfigControllerV3#deleteConfigs`: for each id, look up the
    // config, skip when absent or when its tenant differs from the requested
    // namespace, then delete through `configOperationService.deleteConfig`.
    for id in ids {
        match persistence.config_find_by_ids(&[id]).await {
            Ok(configs) => {
                for config in configs {
                    if config.tenant != namespace_id {
                        continue;
                    }
                    if let Err(e) = persistence
                        .config_delete(
                            &config.data_id,
                            &config.group,
                            &config.tenant,
                            "",
                            &client_ip,
                            &src_user,
                        )
                        .await
                    {
                        tracing::error!(error = %e, id, "Failed to batch delete config");
                        return model::common::Result::<String>::http_response(
                            500,
                            error::SERVER_ERROR.code,
                            e.to_string(),
                            String::new(),
                        );
                    }
                    notifier.notify_change(&config.tenant, &config.group, &config.data_id);
                }
            }
            Err(e) => {
                tracing::error!(error = %e, id, "Failed to find config for batch delete");
                return model::common::Result::<String>::http_response(
                    500,
                    error::SERVER_ERROR.code,
                    e.to_string(),
                    String::new(),
                );
            }
        }
    }

    model::common::Result::<bool>::http_success(true)
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct MetadataForm {
    pub data_id: String,
    pub group_name: String,
    pub namespace_id: String,
    /// Upstream `ConfigForm` fields are nullable: omitted means no update,
    /// `""` explicitly clears the field.
    pub config_tags: Option<String>,
    pub desc: Option<String>,
}

/// PUT /v3/admin/cs/config/metadata
///
/// Upstream `ConfigControllerV3#publishConfigMetadata`: `ConfigFormV3.validate`
/// (groupName then dataId) then update metadata and notify change.
#[put("metadata")]
async fn update_metadata(
    req: HttpRequest,
    data: web::Data<AppState>,
    notifier: web::Data<Arc<ConfigChangeNotifier>>,
    body: web::Bytes,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Write)
            .sign_type(SignType::Config)
            .api_type(ApiType::AdminApi)
            .build()
    );

    let form: MetadataForm = match parse_admin_params(&req, &body) {
        Ok(form) => form,
        Err(resp) => return resp,
    };
    if let Err(resp) = require_non_blank_param(Some(&form.group_name), "groupName") {
        return resp;
    }
    if let Err(resp) = require_non_blank_param(Some(&form.data_id), "dataId") {
        return resp;
    }

    let namespace_id = normalize_namespace(&form.namespace_id);

    // Upstream `updateConfigInfoMetadata` throws NacosException(NOT_FOUND)
    // when the target config is missing, which the global handler turns into
    // HTTP 404 with code 500 (SERVER_ERROR) and the not-found detail.
    match data
        .persistence()
        .config_find_one(&form.data_id, &form.group_name, &namespace_id)
        .await
    {
        Ok(Some(_)) => {}
        Ok(None) => {
            return model::common::Result::<String>::http_response(
                404,
                error::SERVER_ERROR.code,
                error::SERVER_ERROR.message.to_string(),
                format!(
                    "config is not found for dataId={}, group={}",
                    form.data_id, form.group_name
                ),
            );
        }
        Err(e) => return admin_server_error(e.to_string()),
    }

    match data
        .persistence()
        .config_update_metadata(
            &form.data_id,
            &form.group_name,
            &namespace_id,
            form.config_tags.as_deref(),
            form.desc.as_deref(),
        )
        .await
    {
        Ok(_) => {
            notifier.notify_change(&namespace_id, &form.group_name, &form.data_id);
            model::common::Result::<bool>::http_success(true)
        }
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
    #[serde(default)]
    pub source_namespace_id: Option<String>,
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
    let mut source_namespace_id = params
        .source_namespace_id
        .as_deref()
        .unwrap_or("")
        .trim()
        .to_string();
    if source_namespace_id.is_empty() {
        source_namespace_id = namespace_id.clone();
    }

    let persistence = data.persistence();
    for ns in [&source_namespace_id, &namespace_id] {
        if ns != DEFAULT_NAMESPACE_ID && !persistence.namespace_check(ns).await.unwrap_or(false) {
            // Upstream `ConfigCloneService` returns HTTP 200 with a failure
            // Result whose data carries `succCount: 0`.
            return model::common::Result::<serde_json::Value>::http_response(
                200,
                error::NAMESPACE_NOT_EXIST.code,
                error::NAMESPACE_NOT_EXIST.message.to_string(),
                serde_json::json!({"succCount": 0}),
            );
        }
    }

    let src_user = resolve_src_user(&req, params.src_user.clone());
    let src_ip = req
        .connection_info()
        .realip_remote_addr()
        .unwrap_or_default()
        .to_owned();

    // Collect source config IDs
    let ids: Vec<i64> = clone_infos.iter().map(|c| c.config_id).collect();
    let id_map: HashMap<i64, &ConfigCloneInfo> =
        clone_infos.iter().map(|c| (c.config_id, c)).collect();

    // Fetch source configs by IDs, restricted to the source namespace
    // (upstream `findAllConfigInfo4Export(null, null, sourceNamespaceId, null, idList)`).
    let source_configs: Vec<batata_persistence::ConfigStorageData> =
        match persistence.config_find_by_ids(&ids).await {
            Ok(configs) => configs
                .into_iter()
                .filter(|config| config.tenant == source_namespace_id)
                .collect(),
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
        return model::common::Result::<serde_json::Value>::http_response(
            200,
            error::DATA_EMPTY.code,
            error::DATA_EMPTY.message.to_string(),
            serde_json::json!({"succCount": 0}),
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

/// GET /v3/admin/cs/config/listener
///
/// Upstream `ConfigControllerV3#getListeners`: returns the config listener
/// state (`queryType="config"`, `listenersStatus` map), equivalent to the
/// `/v3/admin/cs/listener` route.
#[get("listener")]
async fn get_config_listeners(
    req: HttpRequest,
    data: web::Data<AppState>,
    params: web::Query<super::listener::ListenerQuery>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Write)
            .sign_type(SignType::Config)
            .api_type(ApiType::AdminApi)
            .build()
    );

    super::listener::listener_state_response(&data, &params).await
}

/// Builds the Actix web `Scope` of routes for this module.
pub fn routes() -> actix_web::Scope {
    web::scope("/config")
        .service(get_config)
        .service(get_config_listeners)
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
        .service(get_gray_config)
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
            let expected = if kind == "beta" {
                "Config is not in beta."
            } else {
                "Config gray version not found."
            };
            assert_eq!(parsed["data"].as_str().unwrap(), expected);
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

    // ==================== Upstream gray contract tests ====================

    async fn admin_error_parts(resp: HttpResponse) -> (u16, serde_json::Value) {
        let status = resp.status().as_u16();
        let body = actix_web::body::to_bytes(resp.into_body()).await.unwrap();
        let parsed: serde_json::Value = serde_json::from_slice(&body).unwrap();
        (status, parsed)
    }

    #[actix_web::test]
    async fn exported_contract_error_codes_and_messages_match_helpers() {
        let contract: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../../../compat/nacos/gray-contract/contract.json"
        ))
        .expect("contract JSON");
        let codes = &contract["errorCodes"];
        let (status, body) = admin_error_parts(admin_param_missing("grayName")).await;
        assert_eq!(status, 400);
        assert_eq!(body["code"], codes["PARAMETER_MISSING"]["code"]);
        assert_eq!(body["message"], codes["PARAMETER_MISSING"]["message"]);
        assert_eq!(
            body["data"],
            "Required parameter 'grayName' type String is not present"
        );

        let (status, body) = admin_error_parts(admin_param_validate("invalid grayName : x")).await;
        assert_eq!(status, 400);
        assert_eq!(body["code"], codes["PARAMETER_VALIDATE_ERROR"]["code"]);
        assert_eq!(
            body["message"],
            codes["PARAMETER_VALIDATE_ERROR"]["message"]
        );
        assert_eq!(body["data"], "invalid grayName : x");

        let (status, body) = admin_error_parts(admin_cas_conflict_message(true)).await;
        assert_eq!(status, 500);
        assert_eq!(body["code"], codes["CAS_PUBLISH_GRAY"]["code"]);
        assert_eq!(body["data"], codes["CAS_PUBLISH_GRAY"]["detail"]);

        let (status, body) = admin_error_parts(admin_cas_conflict_message(false)).await;
        assert_eq!(status, 500);
        assert_eq!(body["code"], codes["CAS_PUBLISH_FORMAL"]["code"]);
        assert_eq!(body["data"], codes["CAS_PUBLISH_FORMAL"]["detail"]);
    }

    #[actix_web::test]
    async fn core_param_validation_matches_upstream_messages() {
        let cases: [(&str, &str, &str, &str); 5] = [
            ("bad/id", "G", "c", "invalid dataId : bad/id"),
            ("d", "bad group", "c", "invalid group : bad group"),
            ("d", "G", "   ", "content is blank :    "),
            ("d", "G", "", "content is blank : "),
            ("d", "G", "12345", "invalid content, over 4"),
        ];
        for (data_id, group, content, expected) in cases {
            let (status, body) = admin_error_parts(
                validate_core_config_params(4, data_id, group, content).unwrap_err(),
            )
            .await;
            assert_eq!(status, 400, "{expected}");
            assert_eq!(body["code"], 20002, "{expected}");
            assert_eq!(body["data"], expected);
        }
        assert!(validate_core_config_params(4, "d", "G", "1234").is_ok());
    }

    #[actix_web::test]
    async fn page_validation_matches_upstream_page_form() {
        assert!(validate_page_params(1, 1).is_ok());
        assert!(validate_page_params(1, 100).is_ok());
        let (status, body) = admin_error_parts(validate_page_params(0, 100).unwrap_err()).await;
        assert_eq!(status, 400);
        assert_eq!(body["code"], 20002);
        assert_eq!(
            body["data"],
            "Required parameter 'pageNo' should be positive integer, current is 0"
        );
        let (status, body) = admin_error_parts(validate_page_params(-1, 100).unwrap_err()).await;
        assert_eq!(status, 400);
        assert_eq!(
            body["data"],
            "Required parameter 'pageNo' should be positive integer, current is -1"
        );
        let (status, body) = admin_error_parts(validate_page_params(1, 0).unwrap_err()).await;
        assert_eq!(status, 400);
        assert_eq!(body["code"], 20002);
        assert_eq!(
            body["data"],
            "Required parameter 'pageSize' should be positive integer, current is 0"
        );
    }

    #[actix_web::test]
    async fn tag_validation_matches_upstream_check_param_v2() {
        assert!(validate_tag_v2("").is_ok());
        assert!(validate_tag_v2("   ").is_ok());
        assert!(validate_tag_v2("canary-1").is_ok());
        assert!(validate_tag_v2(&"a".repeat(16)).is_ok());

        let (status, body) = admin_error_parts(validate_tag_v2("bad tag").unwrap_err()).await;
        assert_eq!(status, 400);
        assert_eq!(body["code"], 20002);
        assert_eq!(body["data"], "invalid tag : bad tag");

        let long_tag = "a".repeat(17);
        let (status, body) = admin_error_parts(validate_tag_v2(&long_tag).unwrap_err()).await;
        assert_eq!(status, 400);
        assert_eq!(body["code"], 20002);
        assert_eq!(body["data"], "too long tag, over 16");
    }

    #[actix_web::test]
    async fn gray_name_validation_matches_upstream_boundaries() {
        assert!(validate_gray_name_controller("gray_1").is_ok());
        let (status, body) = admin_error_parts(admin_param_missing("grayName")).await;
        assert_eq!((status, body["code"].as_i64().unwrap()), (400, 10000));

        for invalid in ["invalid name", "..", ".", "a/b"] {
            let (status, body) =
                admin_error_parts(validate_gray_name_controller(invalid).unwrap_err()).await;
            assert_eq!(status, 400, "{invalid}");
            assert_eq!(body["code"], 20002);
            assert_eq!(body["data"], format!("invalid grayName : {invalid}"));
        }

        assert!(validate_gray_name_v2(&"k".repeat(128)).is_ok());
        let (status, body) =
            admin_error_parts(validate_gray_name_v2(&"k".repeat(129)).unwrap_err()).await;
        assert_eq!(status, 400);
        assert_eq!(body["data"], "too long grayName, over 128");

        // Multibyte names use Java Character.isLetterOrDigit validation;
        // the filename limit counts bytes on Linux, chars on macOS and UTF-16
        // code units after Windows path encoding.
        let cjk85 = "\u{6c49}".repeat(85);
        assert!(
            validate_gray_name_v2(&cjk85).is_ok(),
            "85 CJK chars: 255 UTF-8 bytes"
        );
        let cjk_overflow = format!("{cjk85}a");
        let overflow_result = validate_gray_name_v2(&cjk_overflow);
        if cfg!(target_os = "linux") {
            let (status, body) = admin_error_parts(overflow_result.unwrap_err()).await;
            assert_eq!(status, 400);
            assert_eq!(
                body["data"],
                "too long grayName after path encoding, over 255"
            );
        } else {
            assert!(overflow_result.is_ok(), "char/UTF-16 length 86 fits limit");
        }
        let cjk128 = "\u{6c49}".repeat(128);
        let cjk128_result = validate_gray_name_v2(&cjk128);
        if cfg!(target_os = "linux") {
            let (status, body) = admin_error_parts(cjk128_result.unwrap_err()).await;
            assert_eq!(status, 400);
            assert_eq!(
                body["data"],
                "too long grayName after path encoding, over 255"
            );
        } else {
            assert!(cjk128_result.is_ok(), "128 UTF-16 code units fit limit");
        }

        // Windows path encoding expands each ':' to four characters.
        let colons63 = format!("{}abc", ":".repeat(63));
        let colons64 = ":".repeat(64);
        if cfg!(windows) {
            assert!(validate_gray_name_v2(&colons63).is_ok());
            let (status, body) =
                admin_error_parts(validate_gray_name_v2(&colons64).unwrap_err()).await;
            assert_eq!(status, 400);
            assert_eq!(
                body["data"],
                "too long grayName after path encoding, over 255"
            );
        } else {
            assert!(validate_gray_name_v2(&colons63).is_ok());
            assert!(validate_gray_name_v2(&colons64).is_ok());
        }
    }

    #[actix_web::test]
    async fn advance_info_validation_matches_upstream_limits() {
        assert!(validate_config_advance_info("", "", "", "", "", "").is_ok());
        let too_many_tags = "1,2,3,4,5,6";
        let (status, body) = admin_error_parts(
            validate_config_advance_info(too_many_tags, "", "", "", "", "").unwrap_err(),
        )
        .await;
        assert_eq!(status, 400);
        assert_eq!(body["data"], "too much config_tags, over 5");

        let cases = [
            (
                "a".repeat(65),
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                "too long tag, over 64",
            ),
            (
                String::new(),
                "d".repeat(129),
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                "too long desc, over 128",
            ),
            (
                String::new(),
                String::new(),
                "u".repeat(33),
                String::new(),
                String::new(),
                String::new(),
                "too long use, over 32",
            ),
            (
                String::new(),
                String::new(),
                String::new(),
                "e".repeat(33),
                String::new(),
                String::new(),
                "too long effect, over 32",
            ),
            (
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                "t".repeat(33),
                String::new(),
                "too long type, over 32",
            ),
            (
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                "s".repeat(32769),
                "too long schema, over 32768",
            ),
        ];
        for (tags, desc, r#use, effect, r#type, schema, expected) in cases {
            let (status, body) = admin_error_parts(
                validate_config_advance_info(&tags, &desc, &r#use, &effect, &r#type, &schema)
                    .unwrap_err(),
            )
            .await;
            assert_eq!(status, 400);
            assert_eq!(body["code"], 20002);
            assert_eq!(body["data"], expected);
        }
    }

    #[actix_web::test]
    async fn gray_rule_validation_error_codes_match_upstream() {
        let (status, body) = admin_error_parts(
            build_gray_rule_json("unknown", "1.0.0", "region=hz", 0).unwrap_err(),
        )
        .await;
        assert_eq!(status, 400);
        assert_eq!(body["code"], 20012);
        assert_eq!(body["message"], "config gray rule version invalid");

        let (status, body) =
            admin_error_parts(build_gray_rule_json("tagv2", "1.0.0", "region", 0).unwrap_err())
                .await;
        assert_eq!(status, 400);
        assert_eq!(body["code"], 20011);
        assert_eq!(body["message"], "config gray rule format invalid");

        let json = build_gray_rule_json("tagv2", "1.0.0", "region=hz,sh", 7).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed["type"], "tagv2");
        assert_eq!(parsed["version"], "1.0.0");
        assert_eq!(parsed["expr"], "region=hz,sh");
        assert_eq!(parsed["priority"], 7);
    }

    #[actix_web::test]
    async fn gray_publish_validation_order_matches_upstream() {
        let mut form = GrayPublishForm::default();
        let (status, body) =
            admin_error_parts(validate_gray_publish_request(&form, 100).unwrap_err()).await;
        assert_eq!((status, body["code"].as_i64().unwrap()), (400, 10000));
        assert_eq!(
            body["data"],
            "Required parameter 'groupName' type String is not present"
        );

        form.group_name = "DEFAULT_GROUP".into();
        let (_, body) =
            admin_error_parts(validate_gray_publish_request(&form, 100).unwrap_err()).await;
        assert_eq!(
            body["data"],
            "Required parameter 'dataId' type String is not present"
        );

        form.data_id = "app.yml".into();
        let (_, body) =
            admin_error_parts(validate_gray_publish_request(&form, 100).unwrap_err()).await;
        assert_eq!(
            body["data"],
            "Required parameter 'content' type String is not present"
        );

        form.content = "k=v".into();
        let (_, body) =
            admin_error_parts(validate_gray_publish_request(&form, 100).unwrap_err()).await;
        assert_eq!(
            body["data"],
            "Required parameter 'grayName' type String is not present"
        );

        form.gray_name = "gray_1".into();
        let (_, body) =
            admin_error_parts(validate_gray_publish_request(&form, 100).unwrap_err()).await;
        assert_eq!(
            body["data"],
            "Required parameter 'grayRuleExp' type String is not present"
        );

        form.gray_rule_exp = "region=hz".into();
        let (_, body) =
            admin_error_parts(validate_gray_publish_request(&form, 100).unwrap_err()).await;
        assert_eq!(
            body["data"],
            "Required parameter 'grayVersion' type String is not present"
        );

        form.gray_version = "1.0.0".into();
        let (group, data_id, content) = validate_gray_publish_request(&form, 100).unwrap();
        assert_eq!(
            (group.as_str(), data_id.as_str(), content.as_str()),
            ("DEFAULT_GROUP", "app.yml", "k=v")
        );

        // grayMatchRuleExp overrides grayRuleExp when non-blank.
        form.gray_rule_exp = "".into();
        form.gray_match_rule_exp = "region=sh".into();
        assert!(validate_gray_publish_request(&form, 100).is_ok());
    }

    #[actix_web::test]
    async fn admin_params_merge_query_and_form_body() {
        // Upstream OpenAPI IT posts `/gray?dataId=...&grayType=...` with other
        // fields in the query; SDKs post a form body. Both must bind.
        let req = actix_web::test::TestRequest::post()
            .uri("/v3/admin/cs/config/gray?grayType=tagv2&grayMatchRuleExp=region%3Dsh")
            .insert_header(("content-type", "application/x-www-form-urlencoded"))
            .to_http_request();
        let body = b"dataId=app.yml&groupName=DEFAULT_GROUP&content=v&grayName=g1&grayRuleExp=region%3Dhz&grayVersion=1.0.0";
        let form: GrayPublishForm = parse_admin_params(&req, body).unwrap();
        assert_eq!(form.data_id, "app.yml");
        assert_eq!(form.gray_name, "g1");
        assert_eq!(form.gray_type, "tagv2");
        assert_eq!(form.gray_match_rule_exp, "region=sh");
    }

    #[test]
    fn gray_info_dto_matches_upstream_visible_fields() {
        let gray = ConfigGrayStorageData {
            id: 42,
            data_id: "app.yml".into(),
            group: "DEFAULT_GROUP".into(),
            tenant: "public".into(),
            content: "gray".into(),
            md5: "m1".into(),
            app_name: "app".into(),
            gray_name: "tagv2_g1".into(),
            gray_rule: r#"{"type":"tagv2","version":"1.0.0","expr":"region=hz","priority":0}"#
                .into(),
            encrypted_data_key: "".into(),
            src_user: "alice".into(),
            src_ip: "127.0.0.1".into(),
            created_time: 1,
            modified_time: 2,
        };
        let info = to_config_gray_info(&gray);
        let value = serde_json::to_value(&info).unwrap();
        assert_eq!(value["id"], "42");
        assert_eq!(value["dataId"], "app.yml");
        assert_eq!(value["groupName"], "DEFAULT_GROUP");
        assert_eq!(value["namespaceId"], "public");
        assert_eq!(value["content"], "gray");
        assert_eq!(value["md5"], "m1");
        assert_eq!(value["grayName"], "tagv2_g1");
        assert!(
            value["grayRule"]
                .as_str()
                .unwrap()
                .contains(r#""type":"tagv2""#)
        );
        assert_eq!(value["createUser"], "alice");
        // Upstream `ConfigGrayInfo` schema is absent when not provided; Jackson
        // serializes null/absent and upstream IT asserts `!hasNonNull("schema")`.
        assert!(value.get("schema").is_none_or(|v| v.is_null()));
    }

    #[test]
    fn upstream_config_tags_split_drops_trailing_empty_segments() {
        assert_eq!(java_split_comma("a,b,"), vec!["a", "b"]);
        assert_eq!(java_split_comma("a,,b"), vec!["a", "", "b"]);
        assert_eq!(java_split_comma("a,b,c,d,e,").len(), 5);
        assert!(validate_config_advance_info("a,b,c,d,e,", "", "", "", "", "").is_ok());
        assert!(validate_config_advance_info("a,b,c,d,e,f", "", "", "", "", "").is_err());
    }

    #[test]
    fn batch_delete_ids_accepts_repeated_and_csv_params() {
        assert_eq!(
            parse_batch_delete_ids(&["1,2".into(), "3".into(), " 4 ".into()]),
            vec![1, 2, 3, 4]
        );
        assert_eq!(parse_batch_delete_ids(&["[11, 12]".into()]), vec![11, 12]);
        assert!(parse_batch_delete_ids(&["".into()]).is_empty());
    }

    #[test]
    fn import_result_uses_upstream_wire_keys() {
        let result = crate::model::export::ImportResult {
            succ_count: 2,
            skip_count: 1,
            fail_data: vec![crate::model::export::ImportFailItem {
                data_id: "a.yml".into(),
                group: "G".into(),
                reason: String::new(),
            }],
            skip_data: vec![crate::model::export::ImportFailItem {
                data_id: "b.yml".into(),
                group: "G".into(),
                reason: String::new(),
            }],
        };
        let wire = serde_json::to_value(&result).unwrap();
        assert_eq!(wire["succCount"], 2);
        assert_eq!(wire["skipCount"], 1);
        assert_eq!(wire["failData"][0]["dataId"], "a.yml");
        assert_eq!(wire["failData"][0]["group"], "G");
        assert!(wire["failData"][0].get("reason").is_none());
        assert_eq!(wire["skipData"][0]["dataId"], "b.yml");
        assert!(wire.get("successCount").is_none());
        assert!(wire.get("failCount").is_none());

        let empty = crate::model::export::ImportResult::default();
        let wire = serde_json::to_value(&empty).unwrap();
        assert!(wire.get("failData").is_none());
        assert!(wire.get("skipData").is_none());
    }

    #[test]
    fn contract_route_requirements_are_documented() {
        let contract: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../../../compat/nacos/gray-contract/contract.json"
        ))
        .unwrap();
        let routes = contract["routes"].as_array().unwrap();
        let gray_get = routes
            .iter()
            .find(|r| r["method"] == "GET" && r["path"] == "/nacos/v3/admin/cs/config/gray")
            .unwrap();
        assert_eq!(
            gray_get["required"],
            serde_json::json!(["groupName", "dataId", "grayName"])
        );
        assert_eq!(gray_get["notFound"], "Config gray version not found.");
    }
}
