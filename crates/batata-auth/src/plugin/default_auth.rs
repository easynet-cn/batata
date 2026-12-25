//! Default auth plugin and LDAP auth plugin
//!
//! DefaultAuthPlugin: JWT token validation + RBAC via persistence layer
//! LdapAuthPlugin: Composes DefaultAuthPlugin with LDAP authentication for login

use std::sync::Arc;

use batata_common::{
    AuthCheckResult, AuthError, AuthPermission, AuthPlugin, DEFAULT_NAMESPACE_ID, IdentityContext,
    LoginError, LoginResult, TokenError,
};
use tracing::debug;

use crate::model::{
    NON_LOCAL_PASSWORD_SENTINEL, USER_SOURCE_LDAP, normalize_user_source,
    source_allows_password_login,
};
use crate::service::auth::{decode_jwt_token_cached, encode_jwt_token, unblacklist_user};
use crate::service::auth_data::AuthDataService;
use crate::service::ldap::LdapAuthService;
use crate::service::rbac_cache;

/// Default auth plugin — the standard authentication backend.
///
/// Uses JWT tokens for authentication and RBAC via the persistence
/// layer for authorization. Plugin name is "default" for SDK compatibility.
pub struct DefaultAuthPlugin {
    secret_key: String,
    pub(crate) token_expire_seconds: i64,
    /// Backend that supplies users, roles and permissions.
    ///
    /// Swapped by deployment mode: direct storage in merged/server mode, HTTP to
    /// the core in console mode. Token validation and the RBAC decision itself
    /// always happen here, in-process.
    pub(crate) auth_data: Arc<dyn AuthDataService>,
}

impl DefaultAuthPlugin {
    /// Create a new default auth plugin backed by the given JWT secret and auth
    /// data backend.
    pub fn new(
        secret_key: String,
        token_expire_seconds: i64,
        auth_data: Arc<dyn AuthDataService>,
    ) -> Self {
        Self {
            secret_key,
            token_expire_seconds,
            auth_data,
        }
    }

    /// Validate a JWT token and return the username
    fn validate_token(&self, token: &str) -> Result<String, TokenError> {
        match decode_jwt_token_cached(token, &self.secret_key) {
            Ok(data) => Ok(data.claims.sub),
            Err(e) => Err(self.map_jwt_error(e)),
        }
    }

    /// Map jsonwebtoken errors to TokenError with rich context
    fn map_jwt_error(&self, e: jsonwebtoken::errors::Error) -> TokenError {
        match e.kind() {
            jsonwebtoken::errors::ErrorKind::ExpiredSignature => {
                // Estimate expired_at from current time + token cache delay
                TokenError::TokenExpired {
                    expired_at: batata_common::datetime::Utc::now(),
                }
            }
            jsonwebtoken::errors::ErrorKind::InvalidToken => TokenError::TokenMalformed,
            jsonwebtoken::errors::ErrorKind::InvalidSignature => TokenError::TokenSignatureInvalid,
            jsonwebtoken::errors::ErrorKind::InvalidAudience => TokenError::TokenAudienceMismatch,
            jsonwebtoken::errors::ErrorKind::InvalidIssuer => TokenError::TokenIssuerMismatch,
            jsonwebtoken::errors::ErrorKind::ImmatureSignature => TokenError::TokenNotYetValid {
                valid_from: batata_common::datetime::Utc::now(),
            },
            _ => TokenError::DecodeError(e.to_string()),
        }
    }

    /// Generate a JWT token for a user
    pub(crate) fn generate_token(&self, username: &str) -> Result<String, String> {
        encode_jwt_token(username, &self.secret_key, self.token_expire_seconds)
            .map_err(|e| format!("failed to generate token: {}", e))
    }

    /// Check if a user has the global admin role
    ///
    /// Reads through the shared RBAC cache, so a warmed entry costs no
    /// storage round-trip.
    pub(crate) async fn is_global_admin(&self, username: &str) -> bool {
        rbac_cache::is_global_admin(&*self.auth_data, username).await
    }

    /// Verify password against stored hash.
    ///
    /// Returns detailed LoginError for different failure scenarios:
    /// - UserNotFound: user does not exist
    /// - PasswordError: password is incorrect
    /// - ExternalUser: user is managed by external provider (OAuth, LDAP)
    async fn verify_credentials(&self, username: &str, password: &str) -> Result<(), LoginError> {
        let user = self
            .auth_data
            .user_find_by_username(username)
            .await
            .map_err(|e| LoginError::Internal(format!("failed to find user: {}", e)))?;

        match user {
            None => Err(LoginError::UserNotFound),
            Some(user) => {
                let source = normalize_user_source(Some(&user.source));

                if !source_allows_password_login(&source) {
                    return Err(LoginError::ExternalUser(source));
                }

                let password = password.to_string();
                let stored_hash = user.password.clone();
                // bcrypt cost 10 is ~60-100 ms of CPU and must not run on the
                // single-threaded Actix/Raft runtime.
                let valid = batata_common::blocking::run_blocking(move || {
                    bcrypt::verify(&password, &stored_hash).unwrap_or(false)
                })
                .await;

                if !valid {
                    return Err(LoginError::PasswordError);
                }

                Ok(())
            }
        }
    }
}

#[async_trait::async_trait]
impl AuthPlugin for DefaultAuthPlugin {
    fn plugin_name(&self) -> &str {
        "default"
    }

    fn is_login_enabled(&self) -> bool {
        true
    }

    async fn validate_identity(&self, identity: &mut IdentityContext) -> AuthCheckResult {
        let token = match &identity.token {
            Some(t) if !t.is_empty() => t.clone(),
            _ => {
                return AuthCheckResult::fail(AuthError::Token(TokenError::TokenMissing));
            }
        };

        match self.validate_token(&token) {
            Ok(username) => {
                identity.username = username.clone();
                identity.authenticated = true;
                identity.is_global_admin = self.is_global_admin(&username).await;

                AuthCheckResult::success()
            }
            Err(token_error) => AuthCheckResult::fail(AuthError::Token(token_error)),
        }
    }

    async fn validate_authority(
        &self,
        identity: &IdentityContext,
        permission: &AuthPermission,
    ) -> AuthCheckResult {
        if !identity.authenticated {
            return AuthCheckResult::fail(AuthError::NotAuthenticated);
        }

        // Load roles through the shared RBAC cache
        let roles = rbac_cache::roles(&*self.auth_data, &identity.username).await;

        if roles.is_empty() {
            return AuthCheckResult::fail(AuthError::NoRolesFound);
        }

        // Load permissions for all roles, also through the cache
        let permissions = rbac_cache::permissions(&*self.auth_data, &roles).await;

        // Check if any permission matches the requested resource+action
        // Uses the same regex escaping logic as the original secured! macro
        let has_permission = roles.iter().any(|role| {
            permissions.iter().filter(|p| p.role == role.role).any(|p| {
                let mut perm_resource = regex::escape(&p.resource).replace("\\*", ".*");

                if perm_resource.starts_with(':') {
                    perm_resource = format!("{}{}", DEFAULT_NAMESPACE_ID, perm_resource);
                }

                let regex_match =
                    batata_common::regex_matches(&perm_resource, &permission.resource);

                p.action.contains(&permission.action) && regex_match
            })
        });

        if has_permission {
            AuthCheckResult::success()
        } else {
            debug!(
                username = %identity.username,
                resource = %permission.resource,
                action = %permission.action,
                "authorization failed"
            );
            AuthCheckResult::fail(AuthError::PermissionDenied {
                resource: permission.resource.clone(),
            })
        }
    }

    async fn login(&self, username: &str, password: &str) -> Result<LoginResult, LoginError> {
        // Verify credentials - returns specific error for each failure case
        self.verify_credentials(username, password).await?;

        // Clear user from blacklist on successful login
        unblacklist_user(username);

        let token = self
            .generate_token(username)
            .map_err(LoginError::Internal)?;
        let is_admin = self.is_global_admin(username).await;

        Ok(LoginResult {
            token,
            token_ttl: self.token_expire_seconds,
            username: username.to_string(),
            is_global_admin: is_admin,
        })
    }

    async fn is_global_admin(&self, username: &str) -> bool {
        self.is_global_admin(username).await
    }
}

// ============================================================================
// LDAP Auth Plugin
// ============================================================================

/// LDAP auth plugin — composes DefaultAuthPlugin with LDAP for login.
///
/// Token validation and RBAC are shared with the inner DefaultAuthPlugin
/// because LDAP users also get JWT tokens after login.
/// Login flow: admin users → default plugin; others → LDAP bind.
pub struct LdapAuthPlugin {
    default_plugin: DefaultAuthPlugin,
    ldap_service: LdapAuthService,
}

impl LdapAuthPlugin {
    /// Compose a default auth plugin with an LDAP authentication service.
    pub fn new(default_plugin: DefaultAuthPlugin, ldap_service: LdapAuthService) -> Self {
        Self {
            default_plugin,
            ldap_service,
        }
    }
}

#[async_trait::async_trait]
impl AuthPlugin for LdapAuthPlugin {
    fn plugin_name(&self) -> &str {
        "ldap"
    }

    fn is_login_enabled(&self) -> bool {
        true
    }

    async fn validate_identity(&self, identity: &mut IdentityContext) -> AuthCheckResult {
        self.default_plugin.validate_identity(identity).await
    }

    async fn validate_authority(
        &self,
        identity: &IdentityContext,
        permission: &AuthPermission,
    ) -> AuthCheckResult {
        self.default_plugin
            .validate_authority(identity, permission)
            .await
    }

    async fn is_global_admin(&self, username: &str) -> bool {
        self.default_plugin.is_global_admin(username).await
    }

    async fn login(&self, username: &str, password: &str) -> Result<LoginResult, LoginError> {
        // Admin users always use local auth (bypass LDAP)
        if self.default_plugin.is_global_admin(username).await {
            return self.default_plugin.login(username, password).await;
        }

        // Try LDAP authentication (returns AuthResult directly, not Result)
        let ldap_result = self.ldap_service.authenticate(username, password).await;

        if ldap_result.success {
            debug!(username, "LDAP authentication successful");

            // Ensure user exists in local DB for RBAC
            let user_exists = self
                .default_plugin
                .auth_data
                .user_find_by_username(username)
                .await
                .ok()
                .flatten()
                .is_some();

            if !user_exists {
                // Auto-create the LDAP-backed user with the non-local sentinel
                // and an explicit source marker so password login is rejected.
                let _ = self
                    .default_plugin
                    .auth_data
                    .user_create_with_source(
                        username,
                        NON_LOCAL_PASSWORD_SENTINEL,
                        true,
                        USER_SOURCE_LDAP,
                    )
                    .await;
                debug!(username, "auto-created local user for LDAP user");
            }

            // Generate JWT token
            unblacklist_user(username);

            let token = self
                .default_plugin
                .generate_token(username)
                .map_err(LoginError::Internal)?;
            let is_admin = self.default_plugin.is_global_admin(username).await;

            Ok(LoginResult {
                token,
                token_ttl: self.default_plugin.token_expire_seconds,
                username: username.to_string(),
                is_global_admin: is_admin,
            })
        } else {
            // LDAP auth failed, try local fallback
            debug!(username, "LDAP auth failed, trying local fallback");

            self.default_plugin.login(username, password).await
        }
    }
}

// ============================================================================
// Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    use batata_consistency::RocksStateMachine;
    use batata_persistence::{AuthPersistence, EmbeddedPersistService, PersistenceService};
    use tempfile::TempDir;

    use crate::service::auth_data::PersistenceAuthDataService;

    /// Bcrypt cost used for fast test hashing. The library minimum is 4;
    /// we use that everywhere in tests to keep the suite snappy.
    const TEST_BCRYPT_COST: u32 = 4;
    const TEST_JWT_SECRET: &str = "dGVzdC1zZWNyZXQta2V5LWZvci11bml0LXRlc3RzLW9ubHk=";
    const TEST_TOKEN_TTL_SECS: i64 = 3600;

    async fn build_plugin() -> (DefaultAuthPlugin, Arc<EmbeddedPersistService>, TempDir) {
        let tmp = TempDir::new().unwrap();
        let sm = RocksStateMachine::new(tmp.path()).await.unwrap();
        let svc = Arc::new(EmbeddedPersistService::from_state_machine(&sm));
        let plugin = DefaultAuthPlugin::new(
            TEST_JWT_SECRET.to_string(),
            TEST_TOKEN_TTL_SECS,
            Arc::new(PersistenceAuthDataService::new(
                svc.clone() as Arc<dyn PersistenceService>
            )),
        );
        (plugin, svc, tmp)
    }

    #[tokio::test]
    async fn local_user_can_log_in_with_password() {
        let (plugin, svc, _tmp) = build_plugin().await;

        let password = "correct horse battery staple";
        let hash = bcrypt::hash(password, TEST_BCRYPT_COST).unwrap();

        AuthPersistence::user_create_with_source(&*svc, "alice", &hash, true, "local")
            .await
            .unwrap();

        let result = plugin.login("alice", password).await;

        assert!(result.is_ok(), "local login should succeed: {:?}", result);

        let login = result.unwrap();

        assert_eq!(login.username, "alice");
        assert!(!login.token.is_empty(), "JWT token must be issued");
    }

    #[tokio::test]
    async fn nonexistent_user_returns_user_not_found() {
        let (plugin, _svc, _tmp) = build_plugin().await;

        let err = plugin.login("nonexistent", "password").await.unwrap_err();

        assert!(
            matches!(err, LoginError::UserNotFound),
            "nonexistent user must return LoginError::UserNotFound, got: {:?}",
            err
        );
    }

    #[tokio::test]
    async fn local_user_with_wrong_password_is_rejected() {
        let (plugin, svc, _tmp) = build_plugin().await;

        let hash = bcrypt::hash("right", TEST_BCRYPT_COST).unwrap();

        AuthPersistence::user_create_with_source(&*svc, "alice", &hash, true, "local")
            .await
            .unwrap();

        let err = plugin.login("alice", "wrong").await.unwrap_err();

        assert!(
            matches!(err, LoginError::PasswordError),
            "wrong password must return LoginError::PasswordError, got: {:?}",
            err
        );
    }

    #[tokio::test]
    async fn oauth_user_cannot_log_in_with_password() {
        let (plugin, svc, _tmp) = build_plugin().await;

        // Simulate what the OAuth handler does: store the sentinel, not a
        // bcrypt of a random UUID, and tag source = "oauth".
        AuthPersistence::user_create_with_source(
            &*svc,
            "oauth_github_123",
            crate::model::NON_LOCAL_PASSWORD_SENTINEL,
            true,
            "oauth",
        )
        .await
        .unwrap();

        let err = plugin
            .login("oauth_github_123", "anything")
            .await
            .unwrap_err();

        assert!(
            matches!(err, LoginError::ExternalUser(ref source) if source == "oauth"),
            "oauth user login must be rejected with LoginError::ExternalUser, got: {:?}",
            err
        );
    }

    #[tokio::test]
    async fn ldap_user_cannot_log_in_with_password() {
        let (plugin, svc, _tmp) = build_plugin().await;

        AuthPersistence::user_create_with_source(
            &*svc,
            "ldap_user",
            crate::model::NON_LOCAL_PASSWORD_SENTINEL,
            true,
            "ldap",
        )
        .await
        .unwrap();

        let err = plugin.login("ldap_user", "password").await.unwrap_err();

        assert!(
            matches!(err, LoginError::ExternalUser(ref source) if source == "ldap"),
            "ldap user must get LoginError::ExternalUser, got: {:?}",
            err
        );
    }

    #[tokio::test]
    async fn user_list_response_exposes_source_for_both_types() {
        let (_plugin, svc, _tmp) = build_plugin().await;

        let hash = bcrypt::hash("pw", TEST_BCRYPT_COST).unwrap();

        AuthPersistence::user_create_with_source(&*svc, "alice", &hash, true, "local")
            .await
            .unwrap();
        AuthPersistence::user_create_with_source(
            &*svc,
            "oauth_user",
            crate::model::NON_LOCAL_PASSWORD_SENTINEL,
            true,
            "oauth",
        )
        .await
        .unwrap();

        let page = AuthPersistence::user_find_page(&*svc, "", 1, 10, false)
            .await
            .unwrap();

        assert_eq!(page.total_count, 2);

        let alice = page
            .page_items
            .iter()
            .find(|u| u.username == "alice")
            .expect("alice present");

        assert_eq!(alice.source, "local");

        let oauth = page
            .page_items
            .iter()
            .find(|u| u.username == "oauth_user")
            .expect("oauth user present");

        assert_eq!(oauth.source, "oauth");
        assert_eq!(
            oauth.password,
            crate::model::NON_LOCAL_PASSWORD_SENTINEL,
            "oauth user's password must be the unmatchable sentinel, not a bcrypt hash"
        );
    }

    #[tokio::test]
    async fn sentinel_never_matches_any_password_via_bcrypt() {
        // Defensive regression: even if someone accidentally feeds the
        // sentinel through bcrypt::verify, it must never succeed.
        let matched = bcrypt::verify("", crate::model::NON_LOCAL_PASSWORD_SENTINEL)
            .ok()
            .unwrap_or(false);

        assert!(
            !matched,
            "sentinel must be a non-bcrypt string so verify() never returns true"
        );
    }
}
