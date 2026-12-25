use std::sync::LazyLock;
use std::time::{Duration, Instant};

use actix_web::{HttpRequest, HttpResponse, Responder, post, web};
use dashmap::DashMap;
use serde::{Deserialize, Serialize};

use crate::api::auth::model::{AUTHORIZATION_HEADER, TOKEN_PREFIX};
use crate::model::AppState;
use crate::model::response::Result as ApiResult;
use batata_common::LoginError;
use batata_common::error::ACCESS_DENIED;

/// Login attempt tracker for rate limiting
struct LoginAttempt {
    count: u32,
    first_attempt: Instant,
    locked_until: Option<Instant>,
}

static LOGIN_ATTEMPTS: LazyLock<DashMap<String, LoginAttempt>> = LazyLock::new(DashMap::new);

/// Maximum failed login attempts before lockout
const MAX_LOGIN_ATTEMPTS: u32 = 5;
/// Lockout duration in seconds
const LOCKOUT_DURATION_SECS: u64 = 300; // 5 minutes
/// Window for counting attempts in seconds
const ATTEMPT_WINDOW_SECS: u64 = 600; // 10 minutes

/// Maximum login requests per minute per client IP, independent of the
/// failed-attempt lockout below. A single bcrypt verification costs ~60-100ms
/// of uninterrupted CPU on an Actix worker, so a flood of valid or invalid
/// credentials would otherwise starve every request on that worker. The cap is
/// deliberately generous so upstream SDK bursts behind a shared NAT address
/// are unaffected.
const MAX_LOGIN_REQUESTS_PER_MINUTE: u32 = 300;
const LOGIN_REQUEST_WINDOW_SECS: u64 = 60;
const MAX_TRACKED_LOGIN_IPS: usize = 10_000;

struct LoginRequestWindow {
    count: u32,
    started_at: Instant,
}

impl Default for LoginRequestWindow {
    fn default() -> Self {
        Self {
            count: 0,
            started_at: Instant::now(),
        }
    }
}

static LOGIN_REQUESTS: LazyLock<DashMap<String, LoginRequestWindow>> = LazyLock::new(DashMap::new);

/// Reject login floods before any bcrypt work is scheduled.
/// Returns the number of seconds to retry when the per-IP cap is exceeded.
fn check_login_flood_limit(client_ip: &str) -> Result<(), u64> {
    if LOGIN_REQUESTS.len() >= MAX_TRACKED_LOGIN_IPS && !LOGIN_REQUESTS.contains_key(client_ip) {
        return Err(LOGIN_REQUEST_WINDOW_SECS);
    }
    let mut entry = LOGIN_REQUESTS.entry(client_ip.to_string()).or_default();
    if entry.started_at.elapsed().as_secs() >= LOGIN_REQUEST_WINDOW_SECS {
        entry.count = 0;
        entry.started_at = Instant::now();
    }
    entry.count += 1;
    if entry.count > MAX_LOGIN_REQUESTS_PER_MINUTE {
        let remaining = LOGIN_REQUEST_WINDOW_SECS
            .saturating_sub(entry.started_at.elapsed().as_secs())
            .max(1);
        return Err(remaining);
    }
    Ok(())
}

fn check_login_rate_limit(client_ip: &str) -> Result<(), String> {
    // Fast path: read-only check first (no mutable lock)
    if let Some(attempt) = LOGIN_ATTEMPTS.get(client_ip)
        && let Some(locked_until) = attempt.locked_until
    {
        let now = Instant::now();
        if now < locked_until {
            let remaining = locked_until.duration_since(now).as_secs();
            return Err(format!(
                "Account locked. Try again in {} seconds.",
                remaining
            ));
        }
    }

    // Slow path: mutable lock only when state needs updating
    if let Some(mut attempt) = LOGIN_ATTEMPTS.get_mut(client_ip) {
        if let Some(locked_until) = attempt.locked_until
            && Instant::now() >= locked_until
        {
            // Lockout expired, reset
            attempt.count = 0;
            attempt.locked_until = None;
            attempt.first_attempt = Instant::now();
        }
        // Check if window expired, reset if so
        if attempt.first_attempt.elapsed().as_secs() > ATTEMPT_WINDOW_SECS {
            attempt.count = 0;
            attempt.first_attempt = Instant::now();
        }
    }
    Ok(())
}

fn record_failed_login(client_ip: &str) {
    let mut entry = LOGIN_ATTEMPTS
        .entry(client_ip.to_string())
        .or_insert(LoginAttempt {
            count: 0,
            first_attempt: Instant::now(),
            locked_until: None,
        });
    entry.count += 1;
    if entry.count >= MAX_LOGIN_ATTEMPTS {
        entry.locked_until = Some(Instant::now() + Duration::from_secs(LOCKOUT_DURATION_SECS));
        tracing::warn!(
            "IP {} locked out after {} failed login attempts",
            client_ip,
            entry.count
        );
    }
}

fn record_successful_login(client_ip: &str) {
    LOGIN_ATTEMPTS.remove(client_ip);
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct LoginResult {
    access_token: String,
    token_ttl: i64,
    global_admin: bool,
    username: String,
}

#[derive(Deserialize)]
struct LoginData {
    username: Option<String>,
    password: Option<String>,
}

#[post("user/login")]
async fn login(
    req: HttpRequest,
    data: web::Data<AppState>,
    form: Option<web::Form<LoginData>>,
    query: Option<web::Query<LoginData>>,
) -> impl Responder {
    internal_login(req, data, form, query).await
}

/// V1 API endpoint for backward compatibility with Nacos SDK
/// Route: POST /v1/auth/users/login
/// Nacos SDK sends username as query param and password as form body
#[post("/login")]
async fn login_v1(
    req: HttpRequest,
    data: web::Data<AppState>,
    form: Option<web::Form<LoginData>>,
    query: Option<web::Query<LoginData>>,
) -> impl Responder {
    internal_login(req, data, form, query).await
}

/// Internal login handler shared by V1 and V3 APIs
async fn internal_login(
    req: HttpRequest,
    data: web::Data<AppState>,
    form: Option<web::Form<LoginData>>,
    query: Option<web::Query<LoginData>>,
) -> HttpResponse {
    // Extract client IP for rate limiting
    let client_ip = req
        .connection_info()
        .realip_remote_addr()
        .unwrap_or("unknown")
        .to_string();

    // Check login flood limit before any bcrypt work, then failed-attempt lockout.
    if let Err(retry_after) = check_login_flood_limit(&client_ip) {
        let mut resp = ApiResult::<String>::http_response(
            429,
            batata_common::error::LOGIN_RATE_LIMITED.code,
            format!(
                "Too many login requests. Please try again in {} seconds.",
                retry_after
            ),
            serde_json::Value::Null,
        );
        resp.headers_mut().insert(
            actix_web::http::header::RETRY_AFTER,
            actix_web::http::header::HeaderValue::from_str(&retry_after.to_string())
                .unwrap_or_else(|_| actix_web::http::header::HeaderValue::from_static("60")),
        );
        return resp;
    }
    if let Err(msg) = check_login_rate_limit(&client_ip) {
        return ApiResult::<String>::http_response(
            429,
            batata_common::error::LOGIN_RATE_LIMITED.code,
            msg,
            serde_json::Value::Null,
        );
    }

    let mut username = String::new();
    let mut password = String::new();

    // Nacos SDK sends username as query param and password as form body,
    // so we merge both sources (query params take precedence for username,
    // form body takes precedence for password).
    if let Some(query_data) = &query {
        if let Some(v) = &query_data.username {
            username = v.to_string();
        }
        if let Some(v) = &query_data.password {
            password = v.to_string();
        }
    }
    if let Some(form_data) = &form {
        if let Some(v) = &form_data.username
            && !v.is_empty()
        {
            username = v.to_string();
        }
        if let Some(v) = &form_data.password
            && !v.is_empty()
        {
            password = v.to_string();
        }
    }

    if username.is_empty() || password.is_empty() {
        record_failed_login(&client_ip);
        return ApiResult::<String>::http_forbidden(
            &ACCESS_DENIED,
            "username or password is empty",
        );
    }

    // When auth is disabled, return a mock token to allow tests and clients
    // to proceed with a valid token structure (mirrors Nacos behavior)
    if !data.configuration.auth_enabled() {
        let login_result = LoginResult {
            access_token: "mock-token-auth-disabled".to_string(),
            token_ttl: 18000,
            global_admin: true,
            username: username.clone(),
        };
        return HttpResponse::Ok()
            .append_header((
                AUTHORIZATION_HEADER,
                format!("{}{}", TOKEN_PREFIX, login_result.access_token),
            ))
            .json(login_result);
    }

    // Delegate to auth plugin for login
    let auth_plugin = match data.auth_plugin.as_ref() {
        Some(p) => p,
        None => {
            return ApiResult::<String>::http_response(
                500,
                batata_common::error::AUTH_PLUGIN_NOT_CONFIGURED.code,
                batata_common::error::AUTH_PLUGIN_NOT_CONFIGURED
                    .message
                    .to_string(),
                serde_json::Value::Null,
            );
        }
    };

    match auth_plugin.login(&username, &password).await {
        Ok(result) => {
            record_successful_login(&client_ip);

            let login_result = LoginResult {
                access_token: result.token.clone(),
                token_ttl: result.token_ttl,
                global_admin: result.is_global_admin,
                username: result.username,
            };

            HttpResponse::Ok()
                .append_header((
                    AUTHORIZATION_HEADER,
                    format!("{}{}", TOKEN_PREFIX, result.token),
                ))
                .json(login_result)
        }
        Err(login_error) => {
            record_failed_login(&client_ip);

            // Map LoginError to specific error code and message
            match &login_error {
                LoginError::UserNotFound => ApiResult::<String>::http_forbidden(
                    &batata_common::error::LOGIN_FAILED,
                    "user not found",
                ),
                LoginError::PasswordError => ApiResult::<String>::http_forbidden(
                    &batata_common::error::USERNAME_OR_PASSWORD_ERROR,
                    "password error",
                ),
                LoginError::ExternalUser(source) => ApiResult::<String>::http_forbidden(
                    &batata_common::error::ACCESS_DENIED,
                    format!(
                        "user is managed by '{}' and cannot log in with a password",
                        source
                    ),
                ),
                LoginError::Internal(msg) => {
                    ApiResult::<String>::http_forbidden(&batata_common::error::SERVER_ERROR, msg)
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_flood_limit_caps_requests_per_ip_without_affecting_other_ips() {
        let ip = "203.0.113.77";
        for _ in 0..MAX_LOGIN_REQUESTS_PER_MINUTE {
            assert_eq!(check_login_flood_limit(ip), Ok(()));
        }
        let retry_after = check_login_flood_limit(ip).unwrap_err();
        assert!((1..=LOGIN_REQUEST_WINDOW_SECS).contains(&retry_after));
        // A different IP is unaffected.
        assert_eq!(check_login_flood_limit("203.0.113.78"), Ok(()));
        // An expired window resets the counter.
        if let Some(mut entry) = LOGIN_REQUESTS.get_mut(ip) {
            entry.started_at = Instant::now() - Duration::from_secs(LOGIN_REQUEST_WINDOW_SECS + 1);
        }
        assert_eq!(check_login_flood_limit(ip), Ok(()));
    }
}
