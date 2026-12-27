// ACL Storage Backend
//
// Provides a unified storage abstraction for ACL data (tokens, policies, roles,
// auth methods, binding rules). Two backends:
// - Memory: instance-level DashMaps (for tests and standalone mode)
// - Persistent: RocksDB as single source of truth (for production/cluster mode)

use std::sync::Arc;

use crate::store::{ConsulStore, rocks::RocksStore};
use dashmap::DashMap;
use serde::{Deserialize, Serialize};
use tracing::error;

use crate::acl::{AclPolicy, AclRole, AclToken, AuthMethod, BindingRule};
use crate::constants::CF_CONSUL_ACL;

/// Storage backend for ACL data.
///
/// When `Persistent`, RocksDB is the single source of truth.
/// When `Memory`, instance-level DashMaps are used (no global state).
#[derive(Clone)]
#[allow(clippy::collapsible_if)]
pub enum AclStore {
    /// In-memory storage (for tests and standalone mode without persistence)
    Memory {
        /// The `item` field.
        tokens: Arc<DashMap<String, AclToken>>,
        /// The `item` field.
        policies: Arc<DashMap<String, AclPolicy>>,
        /// The `item` field.
        roles: Arc<DashMap<String, AclRole>>,
        /// The `item` field.
        auth_methods: Arc<DashMap<String, AuthMethod>>,
        /// The `item` field.
        binding_rules: Arc<DashMap<String, BindingRule>>,
    },
    /// Persistent byte store (RocksDB or the shared external database)
    Persistent {
        #[doc = "The `store` field."]
        store: Arc<dyn ConsulStore>,
    },
}

impl AclStore {
    /// Create an in-memory store
    pub fn memory() -> Self {
        Self::Memory {
            tokens: Arc::new(DashMap::new()),
            policies: Arc::new(DashMap::new()),
            roles: Arc::new(DashMap::new()),
            auth_methods: Arc::new(DashMap::new()),
            binding_rules: Arc::new(DashMap::new()),
        }
    }

    /// Create a persistent store backed by RocksDB
    pub fn persistent(db: Arc<rocksdb::DB>) -> Self {
        Self::Persistent {
            store: Arc::new(RocksStore::new(db)),
        }
    }

    /// Create a persistent store backed by any [`ConsulStore`].
    pub fn persistent_store(store: Arc<dyn ConsulStore>) -> Self {
        Self::Persistent { store }
    }

    // ========================================================================
    // Generic store helpers
    // ========================================================================

    fn persistent_store_ref(&self) -> Option<&Arc<dyn ConsulStore>> {
        match self {
            Self::Persistent { store } => Some(store),
            Self::Memory { .. } => None,
        }
    }

    async fn rocks_get_raw(&self, key: &str) -> Option<Vec<u8>> {
        let store = self.persistent_store_ref()?;
        store
            .get(CF_CONSUL_ACL, key.as_bytes())
            .await
            .ok()
            .flatten()
    }

    async fn rocks_get<T: for<'de> Deserialize<'de>>(&self, key: &str) -> Option<T> {
        let bytes = self.rocks_get_raw(key).await?;
        serde_json::from_slice(&bytes).ok()
    }

    async fn rocks_put<T: Serialize>(&self, key: &str, value: &T) {
        if let Some(store) = self.persistent_store_ref() {
            match serde_json::to_vec(value) {
                Ok(bytes) => {
                    if let Err(e) = store.put(CF_CONSUL_ACL, key.as_bytes(), &bytes).await {
                        error!("Failed to persist ACL '{}': {}", key, e);
                    }
                }
                Err(e) => {
                    error!("Failed to serialize ACL '{}': {}", key, e);
                }
            }
        }
    }

    async fn rocks_put_raw(&self, key: &str, value: &[u8]) {
        if let Some(store) = self.persistent_store_ref()
            && let Err(e) = store.put(CF_CONSUL_ACL, key.as_bytes(), value).await
        {
            error!("Failed to persist ACL '{}': {}", key, e);
        }
    }

    async fn rocks_delete(&self, key: &str) {
        if let Some(store) = self.persistent_store_ref()
            && let Err(e) = store.delete(CF_CONSUL_ACL, key.as_bytes()).await
        {
            error!("Failed to delete ACL '{}': {}", key, e);
        }
    }

    /// List all values with a given key prefix, deserializing each as T.
    async fn rocks_list<T: for<'de> Deserialize<'de>>(&self, prefix: &str) -> Vec<T> {
        let Some(store) = self.persistent_store_ref() else {
            return vec![];
        };
        let rows = match store.scan(CF_CONSUL_ACL, prefix.as_bytes()).await {
            Ok(rows) => rows,
            Err(e) => {
                error!("Failed to list ACL prefix '{}': {}", prefix, e);
                return vec![];
            }
        };
        let mut results = Vec::new();
        for (_, value_bytes) in rows {
            if let Ok(val) = serde_json::from_slice::<T>(&value_bytes) {
                results.push(val);
            }
        }
        results
    }

    // ========================================================================
    // Token operations
    //
    // Keys: token::<secret_id> → JSON
    // Index: token_accessor::<accessor_id> → <secret_id>
    // ========================================================================

    /// The `get_token` method.
    pub async fn get_token(&self, secret_id: &str) -> Option<AclToken> {
        match self {
            Self::Memory { tokens, .. } => tokens.get(secret_id).map(|e| e.value().clone()),
            Self::Persistent { .. } => self.rocks_get(&format!("token::{}", secret_id)).await,
        }
    }

    /// The `put_token` method.
    pub async fn put_token(&self, secret_id: &str, token: &AclToken) {
        match self {
            Self::Memory { tokens, .. } => {
                tokens.insert(secret_id.to_string(), token.clone());
            }
            Self::Persistent { .. } => {
                self.rocks_put(&format!("token::{}", secret_id), token)
                    .await;
                // Maintain accessor → secret_id index
                self.rocks_put_raw(
                    &format!("token_accessor::{}", token.accessor_id),
                    secret_id.as_bytes(),
                )
                .await;
            }
        }
    }

    /// The `delete_token_by_secret` method.
    pub async fn delete_token_by_secret(&self, secret_id: &str) -> Option<AclToken> {
        match self {
            Self::Memory { tokens, .. } => tokens.remove(secret_id).map(|(_, t)| t),
            Self::Persistent { .. } => {
                let token: AclToken = self.rocks_get(&format!("token::{}", secret_id)).await?;
                self.rocks_delete(&format!("token::{}", secret_id)).await;
                self.rocks_delete(&format!("token_accessor::{}", token.accessor_id))
                    .await;
                Some(token)
            }
        }
    }

    /// Find token by accessor_id. Returns (secret_id, token).
    pub async fn find_token_by_accessor(&self, accessor_id: &str) -> Option<(String, AclToken)> {
        match self {
            Self::Memory { tokens, .. } => tokens.iter().find_map(|entry| {
                if entry.value().accessor_id == accessor_id {
                    Some((entry.key().clone(), entry.value().clone()))
                } else {
                    None
                }
            }),
            Self::Persistent { .. } => {
                let secret_id = String::from_utf8(
                    self.rocks_get_raw(&format!("token_accessor::{}", accessor_id))
                        .await?,
                )
                .ok()?;
                let token = self.rocks_get(&format!("token::{}", secret_id)).await?;
                Some((secret_id, token))
            }
        }
    }

    /// The `list_tokens` method.
    pub async fn list_tokens(&self) -> Vec<AclToken> {
        match self {
            Self::Memory { tokens, .. } => tokens.iter().map(|e| e.value().clone()).collect(),
            Self::Persistent { .. } => self.rocks_list("token::").await,
        }
    }

    /// Delete tokens matching a predicate. Returns removed (secret_id, token) pairs.
    pub async fn retain_tokens<F: Fn(&str, &AclToken) -> bool>(
        &self,
        keep: F,
    ) -> Vec<(String, AclToken)> {
        match self {
            Self::Memory { tokens, .. } => {
                let mut removed = Vec::new();
                tokens.retain(|secret_id, token| {
                    if keep(secret_id, token) {
                        true
                    } else {
                        removed.push((secret_id.clone(), token.clone()));
                        false
                    }
                });
                removed
            }
            Self::Persistent { .. } => {
                let all = self.list_tokens().await;
                let mut removed = Vec::new();
                for token in all {
                    let secret_id = token.secret_id.clone().unwrap_or_default();
                    if !keep(&secret_id, &token) {
                        self.rocks_delete(&format!("token::{}", secret_id)).await;
                        self.rocks_delete(&format!("token_accessor::{}", token.accessor_id))
                            .await;
                        removed.push((secret_id, token));
                    }
                }
                removed
            }
        }
    }

    /// Check if a token with the given accessor_id exists (O(1) via index).
    pub async fn has_token_by_accessor(&self, accessor_id: &str) -> bool {
        match self {
            Self::Memory { tokens, .. } => {
                tokens.iter().any(|e| e.value().accessor_id == accessor_id)
            }
            Self::Persistent { .. } => self
                .rocks_get_raw(&format!("token_accessor::{}", accessor_id))
                .await
                .is_some(),
        }
    }

    /// Find token by accessor_id and return it (O(1) via index).
    pub async fn get_token_by_accessor(&self, accessor_id: &str) -> Option<AclToken> {
        self.find_token_by_accessor(accessor_id)
            .await
            .map(|(_, token)| token)
    }

    /// Check if any token matches a predicate.
    /// NOTE: For accessor_id checks, prefer `has_token_by_accessor()` (O(1) vs O(N)).
    pub async fn any_token<F: Fn(&AclToken) -> bool>(&self, f: F) -> bool {
        match self {
            Self::Memory { tokens, .. } => tokens.iter().any(|e| f(e.value())),
            Self::Persistent { .. } => self.list_tokens().await.iter().any(&f),
        }
    }

    /// Find first token matching a predicate.
    /// NOTE: For accessor_id lookups, prefer `get_token_by_accessor()` (O(1) vs O(N)).
    pub async fn find_token<F: Fn(&AclToken) -> bool>(&self, f: F) -> Option<AclToken> {
        match self {
            Self::Memory { tokens, .. } => tokens.iter().find_map(|e| {
                if f(e.value()) {
                    Some(e.value().clone())
                } else {
                    None
                }
            }),
            Self::Persistent { .. } => self.list_tokens().await.into_iter().find(|t| f(t)),
        }
    }

    // ========================================================================
    // Policy operations
    //
    // Keys: policy::<id> → JSON
    // Index: policy_name::<name> → <id>
    // ========================================================================

    /// The `get_policy` method.
    pub async fn get_policy(&self, id_or_name: &str) -> Option<AclPolicy> {
        match self {
            Self::Memory { policies, .. } => policies.get(id_or_name).map(|e| e.value().clone()),
            Self::Persistent { .. } => {
                // Try by ID first
                if let Some(p) = self
                    .rocks_get::<AclPolicy>(&format!("policy::{}", id_or_name))
                    .await
                {
                    return Some(p);
                }
                // Try by name (via secondary index)
                let id = String::from_utf8(
                    self.rocks_get_raw(&format!("policy_name::{}", id_or_name))
                        .await?,
                )
                .ok()?;
                self.rocks_get(&format!("policy::{}", id)).await
            }
        }
    }

    /// The `put_policy` method.
    pub async fn put_policy(&self, policy: &AclPolicy) {
        match self {
            Self::Memory { policies, .. } => {
                policies.insert(policy.id.clone(), policy.clone());
                policies.insert(policy.name.clone(), policy.clone());
            }
            Self::Persistent { .. } => {
                self.rocks_put(&format!("policy::{}", policy.id), policy)
                    .await;
                self.rocks_put_raw(
                    &format!("policy_name::{}", policy.name),
                    policy.id.as_bytes(),
                )
                .await;
            }
        }
    }

    /// Remove a policy by ID. Returns the removed policy if found.
    pub async fn remove_policy(&self, id: &str) -> Option<AclPolicy> {
        match self {
            Self::Memory { policies, .. } => {
                let (_, policy) = policies.remove(id)?;
                policies.remove(&policy.name);
                Some(policy)
            }
            Self::Persistent { .. } => {
                let policy: AclPolicy = self.rocks_get(&format!("policy::{}", id)).await?;
                self.rocks_delete(&format!("policy::{}", id)).await;
                self.rocks_delete(&format!("policy_name::{}", policy.name))
                    .await;
                Some(policy)
            }
        }
    }

    /// Remove the name index for an old name (used when renaming a policy).
    pub async fn remove_policy_name_index(&self, name: &str) {
        match self {
            Self::Memory { policies, .. } => {
                policies.remove(name);
            }
            Self::Persistent { .. } => {
                self.rocks_delete(&format!("policy_name::{}", name)).await;
            }
        }
    }

    /// The `policy_name_exists` method.
    pub async fn policy_name_exists(&self, name: &str) -> bool {
        match self {
            Self::Memory { policies, .. } => policies.contains_key(name),
            Self::Persistent { .. } => self
                .rocks_get_raw(&format!("policy_name::{}", name))
                .await
                .is_some(),
        }
    }

    /// The `list_policies` method.
    pub async fn list_policies(&self) -> Vec<AclPolicy> {
        match self {
            Self::Memory { policies, .. } => {
                let mut seen = std::collections::HashSet::new();
                policies
                    .iter()
                    .filter_map(|entry| {
                        let policy = entry.value();
                        if seen.insert(policy.id.clone()) {
                            Some(policy.clone())
                        } else {
                            None
                        }
                    })
                    .collect()
            }
            Self::Persistent { .. } => self.rocks_list("policy::").await,
        }
    }

    // ========================================================================
    // Role operations
    //
    // Keys: role::<id> → JSON
    // Index: role_name::<name> → <id>
    // ========================================================================

    /// The `get_role` method.
    pub async fn get_role(&self, id_or_name: &str) -> Option<AclRole> {
        match self {
            Self::Memory { roles, .. } => roles.get(id_or_name).map(|e| e.value().clone()),
            Self::Persistent { .. } => {
                if let Some(r) = self
                    .rocks_get::<AclRole>(&format!("role::{}", id_or_name))
                    .await
                {
                    return Some(r);
                }
                let id = String::from_utf8(
                    self.rocks_get_raw(&format!("role_name::{}", id_or_name))
                        .await?,
                )
                .ok()?;
                self.rocks_get(&format!("role::{}", id)).await
            }
        }
    }

    /// The `put_role` method.
    pub async fn put_role(&self, role: &AclRole) {
        match self {
            Self::Memory { roles, .. } => {
                roles.insert(role.id.clone(), role.clone());
                roles.insert(role.name.clone(), role.clone());
            }
            Self::Persistent { .. } => {
                self.rocks_put(&format!("role::{}", role.id), role).await;
                self.rocks_put_raw(&format!("role_name::{}", role.name), role.id.as_bytes())
                    .await;
            }
        }
    }

    /// Remove a role by ID. Returns the removed role if found.
    pub async fn remove_role(&self, id: &str) -> Option<AclRole> {
        match self {
            Self::Memory { roles, .. } => {
                let (_, role) = roles.remove(id)?;
                roles.remove(&role.name);
                Some(role)
            }
            Self::Persistent { .. } => {
                let role: AclRole = self.rocks_get(&format!("role::{}", id)).await?;
                self.rocks_delete(&format!("role::{}", id)).await;
                self.rocks_delete(&format!("role_name::{}", role.name))
                    .await;
                Some(role)
            }
        }
    }

    /// Remove the name index for an old name (used when renaming a role).
    pub async fn remove_role_name_index(&self, name: &str) {
        match self {
            Self::Memory { roles, .. } => {
                roles.remove(name);
            }
            Self::Persistent { .. } => {
                self.rocks_delete(&format!("role_name::{}", name)).await;
            }
        }
    }

    /// The `list_roles` method.
    pub async fn list_roles(&self) -> Vec<AclRole> {
        match self {
            Self::Memory { roles, .. } => {
                let mut seen = std::collections::HashSet::new();
                roles
                    .iter()
                    .filter_map(|entry| {
                        let role = entry.value();
                        if seen.insert(role.id.clone()) {
                            Some(role.clone())
                        } else {
                            None
                        }
                    })
                    .collect()
            }
            Self::Persistent { .. } => self.rocks_list("role::").await,
        }
    }

    // ========================================================================
    // Auth method operations
    //
    // Keys: auth_method::<name> → JSON (keyed by name, no secondary index)
    // ========================================================================

    /// The `get_auth_method` method.
    pub async fn get_auth_method(&self, name: &str) -> Option<AuthMethod> {
        match self {
            Self::Memory { auth_methods, .. } => auth_methods.get(name).map(|e| e.value().clone()),
            Self::Persistent { .. } => self.rocks_get(&format!("auth_method::{}", name)).await,
        }
    }

    /// The `put_auth_method` method.
    pub async fn put_auth_method(&self, method: &AuthMethod) {
        match self {
            Self::Memory { auth_methods, .. } => {
                auth_methods.insert(method.name.clone(), method.clone());
            }
            Self::Persistent { .. } => {
                self.rocks_put(&format!("auth_method::{}", method.name), method)
                    .await;
            }
        }
    }

    /// The `remove_auth_method` method.
    pub async fn remove_auth_method(&self, name: &str) -> bool {
        match self {
            Self::Memory { auth_methods, .. } => auth_methods.remove(name).is_some(),
            Self::Persistent { .. } => {
                let key = format!("auth_method::{}", name);
                let existed = self.rocks_get_raw(&key).await.is_some();
                if existed {
                    self.rocks_delete(&key).await;
                }
                existed
            }
        }
    }

    /// The `list_auth_methods` method.
    pub async fn list_auth_methods(&self) -> Vec<AuthMethod> {
        match self {
            Self::Memory { auth_methods, .. } => {
                auth_methods.iter().map(|e| e.value().clone()).collect()
            }
            Self::Persistent { .. } => self.rocks_list("auth_method::").await,
        }
    }

    // ========================================================================
    // Binding rule operations
    //
    // Keys: binding_rule::<id> → JSON
    // ========================================================================

    /// The `get_binding_rule` method.
    pub async fn get_binding_rule(&self, id: &str) -> Option<BindingRule> {
        match self {
            Self::Memory { binding_rules, .. } => binding_rules.get(id).map(|e| e.value().clone()),
            Self::Persistent { .. } => self.rocks_get(&format!("binding_rule::{}", id)).await,
        }
    }

    /// The `put_binding_rule` method.
    pub async fn put_binding_rule(&self, rule: &BindingRule) {
        match self {
            Self::Memory { binding_rules, .. } => {
                binding_rules.insert(rule.id.clone(), rule.clone());
            }
            Self::Persistent { .. } => {
                self.rocks_put(&format!("binding_rule::{}", rule.id), rule)
                    .await;
            }
        }
    }

    /// The `remove_binding_rule` method.
    pub async fn remove_binding_rule(&self, id: &str) -> bool {
        match self {
            Self::Memory { binding_rules, .. } => binding_rules.remove(id).is_some(),
            Self::Persistent { .. } => {
                let key = format!("binding_rule::{}", id);
                let existed = self.rocks_get_raw(&key).await.is_some();
                if existed {
                    self.rocks_delete(&key).await;
                }
                existed
            }
        }
    }

    /// The `list_binding_rules` method.
    pub async fn list_binding_rules(&self) -> Vec<BindingRule> {
        match self {
            Self::Memory { binding_rules, .. } => {
                binding_rules.iter().map(|e| e.value().clone()).collect()
            }
            Self::Persistent { .. } => self.rocks_list("binding_rule::").await,
        }
    }
}
