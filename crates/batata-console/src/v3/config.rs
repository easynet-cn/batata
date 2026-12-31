//! V3 Console config management API endpoints.
//!
//! Provides endpoints for browsing, querying, and exporting configurations
//! across namespaces, groups, and data IDs.

// actix-web route macros (`#[get]`, `#[post]`, `#[delete]`, ...) expand to a
// struct that cannot carry a doc comment, which trips `missing_docs`. The
// generated struct is an internal implementation detail, so the lint is allowed
// for this module.
#![allow(missing_docs)]

use std::str::FromStr;

use actix_multipart::Multipart;
use actix_web::{
    HttpMessage, HttpRequest, HttpResponse, Responder, Scope, delete, get, http::StatusCode, post,
    web,
};
use futures::StreamExt;
use serde::Deserialize;

use batata_common::datetime::{DateTimeExt, Utc};

use batata_api::config::ConfigListenerInfo;
use batata_common::IdentityContext;
use batata_server_common::{
    ActionTypes, ApiType, Secured, SignType,
    console::api_model::{CloneConfigInfo, ConfigBasicInfo, ConfigDetailInfo, ConfigGrayInfo},
    error, is_valid,
    model::{self, AppState, constants::DEFAULT_NAMESPACE_ID},
    secured,
};

use batata_api::model::Page;
use batata_config::model::{ConfigForm, ConfigType, ExportRequest, ImportRequest};
use batata_server_common::console::api_model::ImportResult;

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
struct DeleteParam {
    pub data_id: String,
    pub group_name: String,
    #[serde(default)]
    pub namespace_id: String,
}

#[get("")]
async fn find_one(
    req: HttpRequest,
    data: web::Data<AppState>,
    params: web::Query<ConfigForm>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Read)
            .sign_type(SignType::Config)
            .api_type(ApiType::ConsoleApi)
            .build()
    );

    let namespace_id = if params.namespace_id.is_empty() {
        DEFAULT_NAMESPACE_ID.to_string()
    } else {
        params.namespace_id.clone()
    };

    let result = match data
        .console_datasource
        .config_find_one(&params.data_id, &params.group_name, &namespace_id)
        .await
    {
        Ok(config) => config,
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

#[get("list")]
async fn search(
    req: HttpRequest,
    data: web::Data<AppState>,
    params: web::Query<SearchPageParam>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Read)
            .sign_type(SignType::Config)
            .api_type(ApiType::ConsoleApi)
            .build()
    );

    let search_param = params.0;
    let tags = search_param
        .config_form
        .config_tags
        .split(",")
        .filter(|e| !e.is_empty())
        .map(|e| e.to_string())
        .collect::<Vec<String>>();
    let types = search_param
        .config_form
        .r#type
        .split(",")
        .filter(|e| !e.is_empty())
        .map(|e| e.to_string())
        .collect::<Vec<String>>();

    let search_ns = if search_param.config_form.namespace_id.is_empty() {
        DEFAULT_NAMESPACE_ID.to_string()
    } else {
        search_param.config_form.namespace_id.clone()
    };

    let result = data
        .console_datasource
        .config_search_page(
            search_param.page_no,
            search_param.page_size,
            &search_ns,
            &search_param.config_form.data_id,
            &search_param.config_form.group_name,
            &search_param.config_form.app_name,
            tags,
            types,
            &search_param.config_form.content,
            false,
        )
        .await;

    match result {
        Ok(page_result) => {
            model::common::Result::<Page<ConfigBasicInfo>>::http_success(page_result)
        }
        Err(err) => model::common::Result::<String>::http_response(
            500,
            error::SERVER_ERROR.code,
            err.to_string(),
            String::new(),
        ),
    }
}

#[post("")]
async fn create_or_update(
    req: HttpRequest,
    data: web::Data<AppState>,
    form: web::Form<ConfigForm>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Write)
            .sign_type(SignType::Config)
            .api_type(ApiType::ConsoleApi)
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

    let mut config_form = form.into_inner();
    let namespace_transferred = config_form.namespace_id.is_empty();

    if namespace_transferred {
        config_form.namespace_id = DEFAULT_NAMESPACE_ID.to_string();
    }

    config_form.namespace_id = config_form.namespace_id.trim().to_string();
    config_form.r#type = ConfigType::from_str(&config_form.r#type)
        .unwrap_or_default()
        .to_string();

    let identity = match req.extensions().get::<IdentityContext>() {
        Some(ctx) => ctx.clone(),
        None => return HttpResponse::Unauthorized().body("Unauthorized"),
    };
    let src_user = config_form.src_user.take().unwrap_or(identity.username);

    let src_ip = req
        .connection_info()
        .realip_remote_addr()
        .unwrap_or_default()
        .to_owned();

    let _ = data
        .console_datasource
        .config_create_or_update(
            &config_form.data_id,
            &config_form.group_name,
            &config_form.namespace_id,
            &config_form.content,
            &config_form.app_name,
            &src_user,
            &src_ip,
            &config_form.config_tags,
            config_form.desc.as_deref().unwrap_or(""),
            &config_form.r#use.unwrap_or_default(),
            &config_form.effect.unwrap_or_default(),
            &config_form.r#type,
            &config_form.schema.unwrap_or_default(),
            &config_form.encrypted_data_key.unwrap_or_default(),
        )
        .await;

    model::common::Result::<bool>::http_success(true)
}

#[delete("")]
async fn delete(
    req: HttpRequest,
    data: web::Data<AppState>,
    params: web::Query<DeleteParam>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Write)
            .sign_type(SignType::Config)
            .api_type(ApiType::ConsoleApi)
            .build()
    );

    let tenant = if params.namespace_id.is_empty() {
        DEFAULT_NAMESPACE_ID.to_string()
    } else {
        params.namespace_id.to_string()
    };

    let client_ip = req
        .connection_info()
        .realip_remote_addr()
        .unwrap_or_default()
        .to_owned();

    let identity = match req.extensions().get::<IdentityContext>() {
        Some(ctx) => ctx.clone(),
        None => return HttpResponse::Unauthorized().body("Unauthorized"),
    };

    let src_user = identity.username;

    if let Err(e) = data
        .console_datasource
        .config_delete(
            &params.data_id,
            &params.group_name,
            &tenant,
            "",
            &client_ip,
            &src_user,
            "",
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

#[get("beta")]
async fn find_beta_one(
    req: HttpRequest,
    data: web::Data<AppState>,
    params: web::Query<ConfigForm>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Read)
            .sign_type(SignType::Config)
            .api_type(ApiType::ConsoleApi)
            .build()
    );

    let beta_ns = if params.namespace_id.is_empty() {
        DEFAULT_NAMESPACE_ID.to_string()
    } else {
        params.namespace_id.clone()
    };

    let result = match data
        .console_datasource
        .config_find_gray_one(&params.data_id, &params.group_name, &beta_ns)
        .await
    {
        Ok(config) => config,
        Err(e) => {
            return model::common::Result::<String>::http_response(
                500,
                error::SERVER_ERROR.code,
                e.to_string(),
                String::new(),
            );
        }
    };

    model::common::Result::<Option<ConfigGrayInfo>>::http_success(result)
}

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
    #[allow(dead_code)]
    pub r#type: String,
    #[serde(default)]
    pub encrypted_data_key: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BetaQueryParam {
    pub data_id: String,
    #[serde(default)]
    pub group_name: String,
    #[serde(default)]
    pub namespace_id: String,
    #[serde(default)]
    pub tenant: String,
}

#[post("beta")]
async fn publish_beta(
    req: HttpRequest,
    data: web::Data<AppState>,
    form: web::Form<BetaPublishForm>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Write)
            .sign_type(SignType::Config)
            .api_type(ApiType::ConsoleApi)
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

    if form.content.is_empty() {
        return model::common::Result::<String>::http_response(
            StatusCode::BAD_REQUEST.as_u16(),
            error::PARAMETER_MISSING.code,
            error::PARAMETER_MISSING.message.to_string(),
            "Required parameter 'content' type String is not present",
        );
    }

    if form.beta_ips.is_empty() {
        return model::common::Result::<String>::http_response(
            StatusCode::BAD_REQUEST.as_u16(),
            error::PARAMETER_MISSING.code,
            error::PARAMETER_MISSING.message.to_string(),
            "Required parameter 'betaIps' type String is not present",
        );
    }

    let mut namespace_id = form.namespace_id.clone();
    if namespace_id.is_empty() {
        namespace_id = DEFAULT_NAMESPACE_ID.to_string();
    }

    let group_name = if form.group_name.is_empty() {
        "DEFAULT_GROUP".to_string()
    } else {
        form.group_name.clone()
    };

    let identity = match req.extensions().get::<IdentityContext>() {
        Some(ctx) => ctx.clone(),
        None => return HttpResponse::Unauthorized().body("Unauthorized"),
    };
    let src_user = identity.username;
    let src_ip = req
        .connection_info()
        .realip_remote_addr()
        .unwrap_or_default()
        .to_owned();

    // Build gray rule from betaIps
    let gray_rule_info = batata_config::model::gray_rule::GrayRulePersistInfo::new_beta(
        &form.beta_ips,
        batata_config::model::gray_rule::BetaGrayRule::PRIORITY,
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
        .console_datasource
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

#[delete("beta")]
async fn delete_beta(
    req: HttpRequest,
    data: web::Data<AppState>,
    params: web::Query<BetaQueryParam>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Write)
            .sign_type(SignType::Config)
            .api_type(ApiType::ConsoleApi)
            .build()
    );

    let mut namespace_id = params.namespace_id.clone();
    if namespace_id.is_empty() {
        namespace_id = params.tenant.clone();
    }
    if namespace_id.is_empty() {
        namespace_id = DEFAULT_NAMESPACE_ID.to_string();
    }

    let client_ip = req
        .connection_info()
        .realip_remote_addr()
        .unwrap_or_default()
        .to_owned();

    let src_user = match req.extensions().get::<IdentityContext>() {
        Some(ctx) => ctx.username.clone(),
        None => return HttpResponse::Unauthorized().body("Unauthorized"),
    };

    if let Err(e) = data
        .console_datasource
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

#[get("listener")]
async fn find_listeners(
    req: HttpRequest,
    data: web::Data<AppState>,
    params: web::Query<ConfigForm>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Read)
            .sign_type(SignType::Config)
            .api_type(ApiType::ConsoleApi)
            .build()
    );

    match data
        .console_datasource
        .config_listener_list(&params.data_id, &params.group_name, &params.namespace_id)
        .await
    {
        Ok(listener_info) => {
            model::common::Result::<Option<ConfigListenerInfo>>::http_success(listener_info)
        }
        Err(e) => model::common::Result::<String>::http_response(
            500,
            error::SERVER_ERROR.code,
            e.to_string(),
            String::new(),
        ),
    }
}

/// Parse upstream `ids` query values (repeated and/or comma-separated).
///
/// Upstream `GET /v3/console/cs/config/export2` accepts `ids=1&ids=2` or
/// `ids=1,2`; `null` entries from the UI are skipped.
fn parse_export_ids(query: &str) -> Result<Vec<i64>, String> {
    let pairs: Vec<(String, String)> =
        serde_urlencoded::from_str(query).map_err(|e| format!("invalid export query: {e}"))?;
    let mut ids = Vec::new();
    for (key, value) in pairs {
        if key != "ids" {
            continue;
        }
        for token in value.split(',') {
            let token = token.trim();
            if token.is_empty() || token.eq_ignore_ascii_case("null") {
                continue;
            }
            let id = token
                .parse::<i64>()
                .map_err(|_| format!("invalid config id {token:?}"))?;
            ids.push(id);
        }
    }
    Ok(ids)
}

async fn export_configs_impl(
    req: HttpRequest,
    data: web::Data<AppState>,
    params: web::Query<ExportRequest>,
    id_filter: Option<Vec<i64>>,
) -> HttpResponse {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Read)
            .sign_type(SignType::Config)
            .api_type(ApiType::ConsoleApi)
            .build()
    );

    let namespace_id = if params.namespace_id.is_empty() {
        DEFAULT_NAMESPACE_ID.to_string()
    } else {
        params.namespace_id.clone()
    };

    // Parse data_ids if provided
    let data_ids = params.data_ids.as_ref().map(|ids| {
        ids.split(',')
            .filter(|s| !s.is_empty())
            .map(|s| s.trim().to_string())
            .collect::<Vec<String>>()
    });

    // Export configs via datasource
    let zip_data = match id_filter {
        Some(ids) if !ids.is_empty() => {
            match data
                .console_datasource
                .config_export_by_ids(
                    &ids,
                    &namespace_id,
                    params.group.as_deref(),
                    params.app_name.as_deref(),
                )
                .await
            {
                Ok(z) => z,
                Err(e) => return HttpResponse::NotFound().body(e.to_string()),
            }
        }
        _ => match data
            .console_datasource
            .config_export(
                &namespace_id,
                params.group.as_deref(),
                data_ids,
                params.app_name.as_deref(),
            )
            .await
        {
            Ok(z) => z,
            Err(e) => return HttpResponse::NotFound().body(e.to_string()),
        },
    };

    let filename = format!("nacos_config_export_{}.zip", Utc::now().format_compact());

    HttpResponse::Ok()
        .content_type("application/zip")
        .insert_header((
            "Content-Disposition",
            format!("attachment;filename={}", filename),
        ))
        .body(zip_data)
}

#[get("export")]
async fn export_configs(
    req: HttpRequest,
    data: web::Data<AppState>,
    params: web::Query<ExportRequest>,
) -> HttpResponse {
    export_configs_impl(req, data, params, None).await
}

/// Upstream `GET .../export2`: exports configs selected by numeric `ids`.
#[get("export2")]
async fn export_configs_v2(
    req: HttpRequest,
    data: web::Data<AppState>,
    params: web::Query<ExportRequest>,
) -> HttpResponse {
    let ids = match parse_export_ids(req.query_string()) {
        Ok(ids) => ids,
        Err(e) => return HttpResponse::BadRequest().body(e),
    };
    export_configs_impl(req, data, params, Some(ids)).await
}

#[post("import")]
async fn import_configs(
    req: HttpRequest,
    data: web::Data<AppState>,
    params: web::Query<ImportRequest>,
    mut payload: Multipart,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Write)
            .sign_type(SignType::Config)
            .api_type(ApiType::ConsoleApi)
            .build()
    );

    let namespace_id = if params.namespace_id.is_empty() {
        DEFAULT_NAMESPACE_ID.to_string()
    } else {
        params.namespace_id.clone()
    };

    let policy = {
        use batata_server_common::console::api_model::SameConfigPolicy;
        let config_policy = params.get_policy();
        match config_policy {
            batata_config::model::export::SameConfigPolicy::Abort => SameConfigPolicy::Abort,
            batata_config::model::export::SameConfigPolicy::Skip => SameConfigPolicy::Skip,
            batata_config::model::export::SameConfigPolicy::Overwrite => {
                SameConfigPolicy::Overwrite
            }
        }
    };

    // Get user info
    let identity = match req.extensions().get::<IdentityContext>() {
        Some(ctx) => ctx.clone(),
        None => return HttpResponse::Unauthorized().body("Unauthorized"),
    };

    let src_user = identity.username;
    let src_ip = req
        .connection_info()
        .realip_remote_addr()
        .unwrap_or_default()
        .to_owned();

    // Read file from multipart
    let mut file_data: Vec<u8> = Vec::new();
    while let Some(Ok(mut field)) = payload.next().await {
        if let Some(content_disposition) = field.content_disposition()
            && content_disposition
                .get_name()
                .map(|n| n == "file")
                .unwrap_or(false)
        {
            while let Some(Ok(chunk)) = field.next().await {
                file_data.extend_from_slice(&chunk);
            }
            break;
        }
    }

    if file_data.is_empty() {
        return model::common::Result::<ImportResult>::http_response(
            StatusCode::BAD_REQUEST.as_u16(),
            error::PARAMETER_MISSING.code,
            error::PARAMETER_MISSING.message.to_string(),
            "No file uploaded",
        );
    }

    // Import configs via datasource
    let result = match data
        .console_datasource
        .config_import(file_data, &namespace_id, policy, &src_user, &src_ip)
        .await
    {
        Ok(r) => r,
        Err(e) => {
            return model::common::Result::<ImportResult>::http_response(
                StatusCode::BAD_REQUEST.as_u16(),
                error::PARAMETER_VALIDATE_ERROR.code,
                error::PARAMETER_VALIDATE_ERROR.message.to_string(),
                format!("Import failed: {}", e),
            );
        }
    };

    model::common::Result::<ImportResult>::http_success(result)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BatchDeleteParam {
    pub ids: String,
}

#[delete("batchDelete")]
async fn batch_delete(
    req: HttpRequest,
    data: web::Data<AppState>,
    params: web::Query<BatchDeleteParam>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Write)
            .sign_type(SignType::Config)
            .api_type(ApiType::ConsoleApi)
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

    let src_user = match req.extensions().get::<IdentityContext>() {
        Some(ctx) => ctx.username.clone(),
        None => return HttpResponse::Unauthorized().body("Unauthorized"),
    };

    match data
        .console_datasource
        .config_batch_delete(&ids, &client_ip, &src_user)
        .await
    {
        Ok(_) => model::common::Result::<bool>::http_success(true),
        Err(e) => model::common::Result::<String>::http_response(
            500,
            error::SERVER_ERROR.code,
            e.to_string(),
            String::new(),
        ),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SearchDetailParam {
    #[serde(flatten)]
    config_form: ConfigForm,
    pub page_no: u64,
    pub page_size: u64,
    #[serde(default)]
    pub config_detail: String,
    #[serde(default = "default_search_type")]
    #[allow(dead_code)]
    pub search: String,
}

fn default_search_type() -> String {
    "blur".to_string()
}

#[get("searchDetail")]
async fn search_detail(
    req: HttpRequest,
    data: web::Data<AppState>,
    params: web::Query<SearchDetailParam>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Read)
            .sign_type(SignType::Config)
            .api_type(ApiType::ConsoleApi)
            .build()
    );

    let tags = params
        .config_form
        .config_tags
        .split(',')
        .filter(|e| !e.is_empty())
        .map(|e| e.to_string())
        .collect::<Vec<String>>();
    let types = params
        .config_form
        .r#type
        .split(',')
        .filter(|e| !e.is_empty())
        .map(|e| e.to_string())
        .collect::<Vec<String>>();

    let content = if params.config_detail.is_empty() {
        &params.config_form.content
    } else {
        &params.config_detail
    };

    match data
        .console_datasource
        .config_search_page(
            params.page_no,
            params.page_size,
            &params.config_form.namespace_id,
            &params.config_form.data_id,
            &params.config_form.group_name,
            &params.config_form.app_name,
            tags,
            types,
            content,
            false,
        )
        .await
    {
        Ok(page_result) => {
            model::common::Result::<Page<ConfigBasicInfo>>::http_success(page_result)
        }
        Err(e) => model::common::Result::<String>::http_response(
            500,
            error::SERVER_ERROR.code,
            e.to_string(),
            String::new(),
        ),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListenerByIpParam {
    pub ip: String,
    #[serde(default)]
    pub all: bool,
    #[serde(default)]
    pub namespace_id: Option<String>,
}

#[get("listener/ip")]
async fn find_listener_by_ip(
    req: HttpRequest,
    data: web::Data<AppState>,
    params: web::Query<ListenerByIpParam>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Read)
            .sign_type(SignType::Config)
            .api_type(ApiType::ConsoleApi)
            .build()
    );

    let namespace_id = params.namespace_id.as_deref().unwrap_or("").to_string();

    match data
        .console_datasource
        .config_listener_list_by_ip(&params.ip, params.all, &namespace_id)
        .await
    {
        Ok(listener_info) => {
            model::common::Result::<ConfigListenerInfo>::http_success(listener_info)
        }
        Err(e) => model::common::Result::<String>::http_response(
            500,
            error::SERVER_ERROR.code,
            e.to_string(),
            String::new(),
        ),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConsoleCloneParam {
    /// Source namespace. Upstream `ConsoleConfigController` uses `namespaceId`
    /// and defaults it to the target namespace when blank.
    #[serde(default, alias = "srcNamespaceId")]
    pub namespace_id: Option<String>,
    pub target_namespace_id: String,
    #[serde(default = "default_clone_policy")]
    pub policy: String,
    #[serde(default)]
    pub src_user: Option<String>,
}

fn default_clone_policy() -> String {
    "ABORT".to_string()
}

#[post("clone")]
async fn clone_config(
    req: HttpRequest,
    data: web::Data<AppState>,
    params: web::Query<ConsoleCloneParam>,
    body: web::Json<Vec<CloneConfigInfo>>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Write)
            .sign_type(SignType::Config)
            .api_type(ApiType::ConsoleApi)
            .build()
    );

    let clone_beans = body.into_inner();
    if clone_beans.is_empty() {
        // Upstream ConfigCloneService returns HTTP 200 with a failure Result
        // whose data carries `succCount: 0`, which cloneConfigWithResult reads.
        return model::common::Result::<serde_json::Value>::http_response(
            StatusCode::OK.as_u16(),
            error::NO_SELECTED_CONFIG.code,
            error::NO_SELECTED_CONFIG.message.to_string(),
            serde_json::json!({"succCount": 0}),
        );
    }

    let mut target_namespace_id = params.target_namespace_id.trim().to_string();
    if target_namespace_id.is_empty() {
        target_namespace_id = DEFAULT_NAMESPACE_ID.to_string();
    }
    // Upstream defaults the source namespace to the target namespace when the
    // caller omits `namespaceId`.
    let src_namespace_id = params
        .namespace_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&target_namespace_id)
        .to_string();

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

    match data
        .console_datasource
        .config_clone(
            &clone_beans,
            &src_namespace_id,
            &target_namespace_id,
            &params.policy,
            &src_user,
            &src_ip,
        )
        .await
    {
        Ok(import_result) => model::common::Result::<ImportResult>::http_success(import_result),
        Err(e) => model::common::Result::<String>::http_response(
            500,
            error::SERVER_ERROR.code,
            e.to_string(),
            String::new(),
        ),
    }
}

/// Register the config management routes under `/cs/config`.
pub fn routes() -> Scope {
    web::scope("/cs/config")
        .service(find_one)
        .service(search)
        .service(search_detail)
        .service(create_or_update)
        .service(delete)
        .service(batch_delete)
        .service(find_beta_one)
        .service(publish_beta)
        .service(delete_beta)
        .service(find_listener_by_ip)
        .service(find_listeners)
        .service(export_configs)
        .service(export_configs_v2)
        .service(import_configs)
        .service(clone_config)
}

#[cfg(test)]
mod tests {
    use super::parse_export_ids;

    #[test]
    fn parse_export_ids_accepts_repeated_and_comma_separated_values() {
        assert_eq!(
            parse_export_ids("namespaceId=public&ids=1,2&ids=3&dataId=a.yaml").unwrap(),
            vec![1, 2, 3]
        );
        assert_eq!(parse_export_ids("ids=null&ids=&ids=7").unwrap(), vec![7]);
        assert!(parse_export_ids("namespaceId=public").unwrap().is_empty());
    }

    #[test]
    fn parse_export_ids_rejects_non_numeric_values() {
        assert!(parse_export_ids("ids=1,abc").is_err());
        assert!(parse_export_ids("ids=-").is_err());
    }
}
