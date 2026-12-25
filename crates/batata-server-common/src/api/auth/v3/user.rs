use actix_web::{HttpMessage, HttpRequest, HttpResponse, Responder, delete, get, post, put, web};
use serde::Deserialize;

use batata_api::model::Page;
use batata_common::error::BatataError;

use crate::api::auth::model::{
    GLOBAL_ADMIN_ROLE, ONLY_IDENTITY, UPDATE_PASSWORD_ENTRY_POINT, User,
};
use crate::api::auth::{auth_data, trusted_console_request};
use crate::model::app_state::AppState;
use crate::model::response::{ConsoleException, Result};
use crate::secured::{IdentityContext, Secured};
use crate::{ActionTypes, ApiType, SignType, secured};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SearchPageParam {
    search: Option<String>,
    username: Option<String>,
    page_no: u64,
    page_size: u64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UserParam {
    username: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateFormData {
    username: String,
    new_password: String,
}

#[get("/user/list")]
async fn search_page(
    req: HttpRequest,
    data: web::Data<AppState>,
    params: web::Query<SearchPageParam>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "console/users")
            .action(ActionTypes::Read)
            .sign_type(SignType::Specified)
            .api_type(ApiType::ConsoleApi)
            // The independently deployed console reads user records over the
            // trusted console-to-server channel (server identity).
            .allow_server_identity(true)
            .build()
    );

    let auth = match auth_data(&data) {
        Ok(service) => service,
        Err(response) => return response,
    };

    let accurate = params.search.clone().unwrap_or_default() == "accurate";
    let mut username = params.username.clone().unwrap_or_default();

    if let Some(stripped) = username.strip_prefix("*") {
        username = stripped.to_string();
    }
    if let Some(stripped) = username.strip_suffix("*") {
        username = stripped.to_string();
    }

    let result = match auth
        .user_find_page(&username, params.page_no, params.page_size, accurate)
        .await
    {
        Ok(page) => {
            // Convert Page<UserInfo> to Page<User>
            let page_items = page
                .page_items
                .into_iter()
                .map(|u| User {
                    username: u.username,
                    password: u.password,
                    source: u.source,
                })
                .collect();
            Page {
                total_count: page.total_count,
                page_number: page.page_number,
                pages_available: page.pages_available,
                page_items,
            }
        }
        Err(e) => {
            tracing::error!("Failed to search users: {}", e);
            return HttpResponse::InternalServerError().json(serde_json::json!({
                "code": 500,
                "message": "Failed to search users from database",
                "data": null
            }));
        }
    };

    Result::<Page<User>>::http_success(result)
}

#[get("/user/search")]
async fn search(
    req: HttpRequest,
    data: web::Data<AppState>,
    params: web::Query<UserParam>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "console/users")
            .action(ActionTypes::Read)
            .sign_type(SignType::Specified)
            .api_type(ApiType::ConsoleApi)
            .allow_server_identity(true)
            .build()
    );

    let auth = match auth_data(&data) {
        Ok(service) => service,
        Err(response) => return response,
    };

    let result = match auth.user_search(&params.username).await {
        Ok(users) => users,
        Err(e) => {
            tracing::error!("Failed to search users: {}", e);
            return HttpResponse::InternalServerError().json(serde_json::json!({
                "code": 500,
                "message": "Failed to search users from database",
                "data": null
            }));
        }
    };

    Result::<Vec<String>>::http_success(result)
}

#[post("/user")]
async fn create(
    req: HttpRequest,
    data: web::Data<AppState>,
    params: web::Form<User>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "console/users")
            .action(ActionTypes::Write)
            .sign_type(SignType::Specified)
            .api_type(ApiType::ConsoleApi)
            // Reachable over the trusted console-to-server channel so an
            // independently deployed console can provision users (e.g. LDAP).
            .allow_server_identity(true)
            .build()
    );

    if params.username.is_empty() || params.password.is_empty() {
        return ConsoleException::handle_illegal_argument_exception(
            "username or password cann't be empty".to_string(),
        );
    }

    let auth = match auth_data(&data) {
        Ok(service) => service,
        Err(response) => return response,
    };

    let user = match auth.user_find_by_username(&params.username).await {
        Ok(u) => u,
        Err(e) => {
            tracing::error!(
                "Failed to check if user '{}' exists: {}",
                params.username,
                e
            );
            return HttpResponse::InternalServerError().json(serde_json::json!({
                "code": 500,
                "message": "Failed to check user existence in database",
                "data": null
            }));
        }
    };

    if user.is_some() {
        return ConsoleException::handle_illegal_argument_exception(format!(
            "user '{}' already exist!",
            params.username
        ));
    }

    // A separated console already hashed the password locally and forwards it
    // over the trusted channel; hashing twice would make the account unusable.
    let password = if trusted_console_request(&req, &data) {
        params.password.clone()
    } else {
        let plaintext = params.password.clone();
        match batata_common::blocking::run_blocking(move || bcrypt::hash(&plaintext, 10u32)).await {
            Ok(hash) => hash,
            Err(e) => {
                tracing::error!("Failed to hash password: {}", e);
                return HttpResponse::InternalServerError().json(serde_json::json!({
                    "code": 500,
                    "message": "Failed to hash password",
                    "data": null
                }));
            }
        }
    };

    let result = auth
        .user_create_with_source(&params.username, &password, true, "local")
        .await;

    match result {
        Ok(()) => Result::<String>::http_success("create user ok!"),
        Err(err) => {
            ConsoleException::handle_exception(req.uri().path().to_string(), err.to_string())
        }
    }
}

#[put("/user")]
async fn update(
    req: HttpRequest,
    data: web::Data<AppState>,
    params: web::Form<UpdateFormData>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "console/user/password")
            .action(ActionTypes::Write)
            .sign_type(SignType::Specified)
            .api_type(ApiType::ConsoleApi)
            .tags(vec![
                ONLY_IDENTITY.to_string(),
                UPDATE_PASSWORD_ENTRY_POINT.to_string()
            ])
            .allow_server_identity(true)
            .build()
    );

    let auth = match auth_data(&data) {
        Ok(service) => service,
        Err(response) => return response,
    };

    // Permission check consistent with Nacos: only global admin or the user themselves
    // can change the password (hasPermission logic from UserControllerV3.java).
    //
    // A separated console already authorized the real user locally and forwards
    // the call with the server identity, so the check is skipped there — the
    // core cannot see the end user's token.
    if data.configuration.auth_enabled() && !trusted_console_request(&req, &data) {
        let identity_context = req
            .extensions()
            .get::<IdentityContext>()
            .cloned()
            .unwrap_or_default();

        let current_username = &identity_context.username;

        // If the user is not changing their own password, check if they are admin
        if current_username != &params.username {
            let is_global_admin = auth
                .role_find_by_username(current_username)
                .await
                .unwrap_or_default()
                .iter()
                .any(|role| role.role == GLOBAL_ADMIN_ROLE);

            if !is_global_admin {
                return HttpResponse::Forbidden().json(Result::<String> {
                    code: 403,
                    message: "authorization failed!".to_string(),
                    data: "authorization failed!".to_string(),
                });
            }
        }
    }

    // As in `create`: the console hashes locally and the core must not hash the
    // forwarded value a second time.
    let hashed_password = if trusted_console_request(&req, &data) {
        params.new_password.clone()
    } else {
        let plaintext = params.new_password.clone();
        match batata_common::blocking::run_blocking(move || bcrypt::hash(&plaintext, 10u32)).await {
            Ok(hash) => hash,
            Err(e) => {
                tracing::error!("Failed to hash password: {}", e);
                return HttpResponse::InternalServerError().json(serde_json::json!({
                    "code": 500,
                    "message": "Failed to hash password",
                    "data": null
                }));
            }
        }
    };

    let result = auth
        .user_update_password(&params.username, &hashed_password)
        .await;

    match result {
        Ok(()) => Result::<String>::http_success("update user ok!"),
        Err(err) => {
            let code = match err.downcast_ref() {
                Some(BatataError::UserNotExist(_)) => 400,
                _ => 500,
            };

            HttpResponse::InternalServerError().json(Result::<String> {
                code,
                message: err.to_string(),
                data: err.to_string(),
            })
        }
    }
}

#[delete("/user")]
async fn delete(
    req: HttpRequest,
    data: web::Data<AppState>,
    params: web::Query<UserParam>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "console/users")
            .action(ActionTypes::Write)
            .sign_type(SignType::Specified)
            .api_type(ApiType::ConsoleApi)
            .allow_server_identity(true)
            .build()
    );

    let auth = match auth_data(&data) {
        Ok(service) => service,
        Err(response) => return response,
    };

    let global_admin = auth
        .role_find_by_username(&params.username)
        .await
        .unwrap_or_default()
        .iter()
        .any(|role| role.role == GLOBAL_ADMIN_ROLE);

    if global_admin {
        return HttpResponse::BadRequest().json(Result::<String> {
            code: 400,
            message: format!("cannot delete admin: {}", params.username),
            data: format!("cannot delete admin: {}", params.username),
        });
    }

    let result = auth.user_delete(&params.username).await;

    match result {
        Ok(()) => Result::<String>::http_success("delete user ok!"),
        Err(err) => {
            let code = match err.downcast_ref() {
                Some(BatataError::UserNotExist(_)) => 400,
                _ => 500,
            };

            HttpResponse::InternalServerError().json(Result::<String> {
                code,
                message: err.to_string(),
                data: err.to_string(),
            })
        }
    }
}
