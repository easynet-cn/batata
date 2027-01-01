//! Embedded (RocksDB) implementations of the Apollo portal/admin persistence traits.
//!
//! Each entity is stored as its `sea_orm` `Model` serialized to JSON inside a
//! dedicated column family. See `store.rs` for the key/value helpers.

use async_trait::async_trait;
use batata_common::datetime::{DateTimeExt, NaiveDateTimeExt, Utc};
use subtle::ConstantTimeEq;

use super::EmbeddedApolloPersistence;
use crate::persistence::embedded::JsonStore;
use crate::persistence::traits::{
    AppNamespacePersistence, AuditLogPersistence, AuditPersistence, AuthorityPersistence,
    ConsumerAuditPersistence, ConsumerPersistence, ConsumerRolePersistence,
    ConsumerTokenPersistence, FavoritePersistence, InstanceConfigPersistence,
    PermissionPersistence, ReleaseHistoryPersistence, RolePersistence, ServerConfigPersistence,
    UserPersistence, UserTokenAuditPersistence, UserTokenPersistence,
};

use batata_consistency::raft::state_machine::{
    CF_APOLLO_APP_NAMESPACE, CF_APOLLO_AUDIT, CF_APOLLO_AUDIT_LOG,
    CF_APOLLO_AUDIT_LOG_DATA_INFLUENCE, CF_APOLLO_AUTHORITIES, CF_APOLLO_CONSUMER,
    CF_APOLLO_CONSUMER_AUDIT, CF_APOLLO_CONSUMER_ROLE, CF_APOLLO_CONSUMER_TOKEN,
    CF_APOLLO_FAVORITE, CF_APOLLO_INSTANCE_CONFIG, CF_APOLLO_PERMISSION, CF_APOLLO_RELEASE_HISTORY,
    CF_APOLLO_ROLE, CF_APOLLO_ROLE_PERMISSION, CF_APOLLO_SERVER_CONFIG, CF_APOLLO_USER_ROLE,
    CF_APOLLO_USER_TOKEN, CF_APOLLO_USER_TOKEN_AUDIT, CF_APOLLO_USERS,
};

use crate::api::dto::{
    AppNamespaceDTO, AuditDTO, ConsumerDTO, ConsumerRoleDTO, FavoriteDTO, InstanceConfigDTO,
    NewAuditLog, NewAuditLogDataInfluence, NewConsumerAudit, NewUserTokenAudit, RoleDTO,
    ServerConfigDTO, UserDTO,
};
use crate::entity::{
    apollo_app_namespace, apollo_audit, apollo_audit_log, apollo_audit_log_data_influence,
    apollo_authorities, apollo_consumer, apollo_consumer_audit, apollo_consumer_role,
    apollo_consumer_token, apollo_favorite, apollo_instance_config, apollo_permission,
    apollo_release_history, apollo_role, apollo_role_permission, apollo_server_config,
    apollo_user_role, apollo_user_token, apollo_user_token_audit, apollo_users,
};

impl EmbeddedApolloPersistence {
    fn store(&self, cf: &'static str) -> JsonStore {
        JsonStore::new(self.db.clone(), cf)
    }

    fn next_id(&self) -> i64 {
        self.portal_id_gen.next_id()
    }
}

#[async_trait]
impl AppNamespacePersistence for EmbeddedApolloPersistence {
    async fn create_app_namespace(
        &self,
        dto: AppNamespaceDTO,
    ) -> anyhow::Result<apollo_app_namespace::Model> {
        let store = self.store(CF_APOLLO_APP_NAMESPACE);
        let key = format!("{}:{}", dto.app_id, dto.name);
        if store
            .aget::<apollo_app_namespace::Model>(key.as_bytes().to_vec())
            .await?
            .is_some()
        {
            anyhow::bail!("AppNamespace already exists: {}/{}", dto.app_id, dto.name);
        }
        let now = Utc::now().naive_utc();
        let created_by = dto
            .data_change_created_by
            .clone()
            .unwrap_or_else(|| "admin".to_string());
        let model = apollo_app_namespace::Model {
            id: self.next_id(),
            name: dto.name,
            app_id: dto.app_id,
            format: dto.format,
            is_public: dto.is_public,
            comment: dto.comment,
            is_deleted: false,
            deleted_at: 0,
            data_change_created_by: created_by.clone(),
            data_change_created_time: now,
            data_change_last_modified_by: Some(created_by),
            data_change_last_time: Some(now),
        };
        store.aput(key.as_bytes().to_vec(), model.clone()).await?;
        Ok(model)
    }

    async fn get_app_namespace(
        &self,
        app_id: &str,
        name: &str,
    ) -> anyhow::Result<Option<apollo_app_namespace::Model>> {
        let store = self.store(CF_APOLLO_APP_NAMESPACE);
        let key = format!("{}:{}", app_id, name);
        Ok(store
            .aget::<apollo_app_namespace::Model>(key.as_bytes().to_vec())
            .await?
            .filter(|m| !m.is_deleted))
    }

    async fn list_app_namespace_by_app(
        &self,
        app_id: &str,
    ) -> anyhow::Result<Vec<apollo_app_namespace::Model>> {
        let store = self.store(CF_APOLLO_APP_NAMESPACE);
        let mut all: Vec<apollo_app_namespace::Model> = store.ascan_all().await?;
        all.retain(|m| m.app_id == app_id && !m.is_deleted);
        all.sort_by(|a, b| b.data_change_created_time.cmp(&a.data_change_created_time));
        Ok(all)
    }

    async fn list_public_app_namespace(&self) -> anyhow::Result<Vec<apollo_app_namespace::Model>> {
        let store = self.store(CF_APOLLO_APP_NAMESPACE);
        let mut all: Vec<apollo_app_namespace::Model> = store.ascan_all().await?;
        all.retain(|m| m.is_public && !m.is_deleted);
        all.sort_by(|a, b| b.data_change_created_time.cmp(&a.data_change_created_time));
        Ok(all)
    }

    async fn delete_app_namespace(
        &self,
        app_id: &str,
        name: &str,
        operator: &str,
    ) -> anyhow::Result<()> {
        let store = self.store(CF_APOLLO_APP_NAMESPACE);
        let key = format!("{}:{}", app_id, name);
        let mut model = store
            .aget::<apollo_app_namespace::Model>(key.as_bytes().to_vec())
            .await?
            .ok_or_else(|| anyhow::anyhow!("AppNamespace not found: {}/{}", app_id, name))?;
        let now = Utc::now().naive_utc();
        model.is_deleted = true;
        model.deleted_at = now.and_utc().timestamp_millis();
        model.data_change_last_modified_by = Some(operator.to_string());
        model.data_change_last_time = Some(now);
        store.aput(key.as_bytes().to_vec(), model.clone()).await?;
        Ok(())
    }
}

#[async_trait]
impl AuditPersistence for EmbeddedApolloPersistence {
    async fn create_audit(&self, dto: AuditDTO) -> anyhow::Result<apollo_audit::Model> {
        let store = self.store(CF_APOLLO_AUDIT);
        let now = Utc::now().naive_utc();
        let created_by = dto
            .data_change_created_by
            .clone()
            .unwrap_or_else(|| "system".to_string());
        let model = apollo_audit::Model {
            is_deleted: false,
            deleted_at: 0,
            id: self.next_id(),
            audit_key: dto.audit_key,
            entity_name: dto.entity_name,
            entity_id: dto.entity_id.parse::<i64>().ok(),
            comment: dto.comment,
            op_name: dto.op_name,
            op_time: now,
            op_by: dto.op_by,
            op_client_ip: dto.op_client_ip,
            detail: dto.detail,
            data_change_created_by: created_by,
            data_change_created_time: now,
            data_change_last_modified_by: None,
            data_change_last_time: Some(now),
        };
        let key = format!("id:{}", model.id);
        store.aput(key.as_bytes().to_vec(), model.clone()).await?;
        Ok(model)
    }

    async fn list_audit(
        &self,
        page: u64,
        size: u64,
    ) -> anyhow::Result<(Vec<apollo_audit::Model>, u64)> {
        let store = self.store(CF_APOLLO_AUDIT);
        let mut all: Vec<apollo_audit::Model> = store.ascan_all().await?;
        all.sort_by(|a, b| b.op_time.cmp(&a.op_time));
        let total = all.len() as u64;
        let page = page.max(1);
        let size = size.max(1);
        let start = ((page - 1) * size) as usize;
        let page_items = if start >= all.len() {
            Vec::new()
        } else {
            all.into_iter().skip(start).take(size as usize).collect()
        };
        Ok((page_items, total))
    }

    async fn list_audit_by_entity(
        &self,
        entity_name: &str,
        entity_id: &str,
    ) -> anyhow::Result<Vec<apollo_audit::Model>> {
        let store = self.store(CF_APOLLO_AUDIT);
        let mut all: Vec<apollo_audit::Model> = store.ascan_all().await?;
        all.retain(|m| {
            m.entity_name == entity_name
                && m.entity_id.map(|id| id.to_string()).as_deref() == Some(entity_id)
        });
        all.sort_by(|a, b| b.op_time.cmp(&a.op_time));
        Ok(all)
    }
}

#[async_trait]
impl ConsumerPersistence for EmbeddedApolloPersistence {
    async fn create_consumer(&self, dto: ConsumerDTO) -> anyhow::Result<apollo_consumer::Model> {
        let store = self.store(CF_APOLLO_CONSUMER);
        let now = Utc::now().naive_utc();
        let created_by = dto
            .data_change_created_by
            .clone()
            .unwrap_or_else(|| "admin".to_string());
        let model = apollo_consumer::Model {
            is_deleted: false,
            deleted_at: 0,
            id: self.next_id(),
            app_id: dto.app_id,
            name: dto.name,
            org_id: dto.org_id,
            org_name: dto.org_name,
            owner_name: dto.owner_name,
            owner_email: dto.owner_email,
            data_change_created_by: created_by,
            data_change_created_time: now,
            data_change_last_modified_by: None,
            data_change_last_time: Some(now),
        };
        let key = format!("id:{}", model.id);
        store.aput(key.as_bytes().to_vec(), model.clone()).await?;
        Ok(model)
    }

    async fn get_consumer(&self, id: i64) -> anyhow::Result<Option<apollo_consumer::Model>> {
        let store = self.store(CF_APOLLO_CONSUMER);
        Ok(store
            .aget::<apollo_consumer::Model>(format!("id:{}", id).as_bytes().to_vec())
            .await?)
    }

    async fn get_consumer_by_app(
        &self,
        app_id: &str,
    ) -> anyhow::Result<Option<apollo_consumer::Model>> {
        let store = self.store(CF_APOLLO_CONSUMER);
        let all: Vec<apollo_consumer::Model> = store.ascan_all().await?;
        Ok(all.into_iter().find(|m| m.app_id == app_id))
    }

    async fn list_consumers(&self) -> anyhow::Result<Vec<apollo_consumer::Model>> {
        let store = self.store(CF_APOLLO_CONSUMER);
        Ok(store.ascan_all().await?)
    }
}

#[async_trait]
impl PermissionPersistence for EmbeddedApolloPersistence {
    async fn create_permission(
        &self,
        permission_type: &str,
        target_id: &str,
        created_by: &str,
    ) -> anyhow::Result<apollo_permission::Model> {
        let store = self.store(CF_APOLLO_PERMISSION);
        let now = Utc::now().naive_utc();
        let model = apollo_permission::Model {
            is_deleted: false,
            deleted_at: 0,
            id: self.next_id(),
            permission_type: permission_type.to_string(),
            target_id: target_id.to_string(),
            data_change_created_by: created_by.to_string(),
            data_change_created_time: now,
            data_change_last_modified_by: None,
            data_change_last_time: Some(now),
        };
        let key = format!("id:{}", model.id);
        store.aput(key.as_bytes().to_vec(), model.clone()).await?;
        Ok(model)
    }

    async fn list_permission_by_target(
        &self,
        target_id: &str,
    ) -> anyhow::Result<Vec<apollo_permission::Model>> {
        let store = self.store(CF_APOLLO_PERMISSION);
        let mut all: Vec<apollo_permission::Model> = store.ascan_all().await?;
        all.retain(|m| m.target_id == target_id);
        Ok(all)
    }

    async fn list_permission_by_type(
        &self,
        permission_type: &str,
    ) -> anyhow::Result<Vec<apollo_permission::Model>> {
        let store = self.store(CF_APOLLO_PERMISSION);
        let mut all: Vec<apollo_permission::Model> = store.ascan_all().await?;
        all.retain(|m| m.permission_type == permission_type);
        Ok(all)
    }

    async fn get_permission_by_id(
        &self,
        id: i64,
    ) -> anyhow::Result<Option<apollo_permission::Model>> {
        let store = self.store(CF_APOLLO_PERMISSION);
        let all: Vec<apollo_permission::Model> = store.ascan_all().await?;
        Ok(all.into_iter().find(|m| m.id == id))
    }
}

#[async_trait]
impl RolePersistence for EmbeddedApolloPersistence {
    async fn create_role(&self, dto: RoleDTO) -> anyhow::Result<apollo_role::Model> {
        let store = self.store(CF_APOLLO_ROLE);
        let now = Utc::now().naive_utc();
        let created_by = dto
            .data_change_created_by
            .clone()
            .unwrap_or_else(|| "admin".to_string());
        let model = apollo_role::Model {
            id: self.next_id(),
            role_name: dto.role_name,
            role_type: dto.role_type,
            target_id: dto.target_id,
            is_deleted: false,
            deleted_at: 0,
            data_change_created_by: created_by,
            data_change_created_time: now,
            data_change_last_modified_by: None,
            data_change_last_time: Some(now),
        };
        let key = format!("id:{}", model.id);
        store.aput(key.as_bytes().to_vec(), model.clone()).await?;
        Ok(model)
    }

    async fn get_role(&self, id: i64) -> anyhow::Result<Option<apollo_role::Model>> {
        let store = self.store(CF_APOLLO_ROLE);
        Ok(store
            .aget::<apollo_role::Model>(format!("id:{}", id).as_bytes().to_vec())
            .await?
            .filter(|m| !m.is_deleted))
    }

    async fn list_role_by_target(
        &self,
        target_id: &str,
    ) -> anyhow::Result<Vec<apollo_role::Model>> {
        let store = self.store(CF_APOLLO_ROLE);
        let mut all: Vec<apollo_role::Model> = store.ascan_all().await?;
        all.retain(|m| m.target_id == target_id && !m.is_deleted);
        Ok(all)
    }

    async fn get_role_by_name(
        &self,
        role_name: &str,
    ) -> anyhow::Result<Option<apollo_role::Model>> {
        let store = self.store(CF_APOLLO_ROLE);
        Ok(store
            .scan_all::<apollo_role::Model>()?
            .into_iter()
            .find(|m| m.role_name == role_name && !m.is_deleted))
    }

    async fn delete_role(&self, id: i64) -> anyhow::Result<()> {
        let store = self.store(CF_APOLLO_ROLE);
        let mut model = store
            .aget::<apollo_role::Model>(format!("id:{}", id).as_bytes().to_vec())
            .await?
            .ok_or_else(|| anyhow::anyhow!("Role not found: {}", id))?;
        let now = Utc::now().naive_utc();
        model.is_deleted = true;
        model.deleted_at = now.and_utc().timestamp_millis();
        store
            .aput(format!("id:{}", id).as_bytes().to_vec(), model.clone())
            .await?;
        Ok(())
    }

    async fn assign_role_permission(
        &self,
        role_id: i64,
        permission_id: i64,
        created_by: &str,
    ) -> anyhow::Result<()> {
        let store = self.store(CF_APOLLO_ROLE_PERMISSION);
        let now = Utc::now().naive_utc();
        let model = apollo_role_permission::Model {
            is_deleted: false,
            deleted_at: 0,
            id: self.next_id(),
            role_id,
            permission_id,
            data_change_created_by: created_by.to_string(),
            data_change_created_time: now,
            data_change_last_modified_by: None,
            data_change_last_time: Some(now),
        };
        let key = format!("id:{}", model.id);
        store.aput(key.as_bytes().to_vec(), model.clone()).await?;
        Ok(())
    }

    async fn remove_role_permission(&self, role_id: i64, permission_id: i64) -> anyhow::Result<()> {
        let store = self.store(CF_APOLLO_ROLE_PERMISSION);
        let all: Vec<apollo_role_permission::Model> = store.ascan_all().await?;
        for m in all {
            if m.role_id == role_id && m.permission_id == permission_id {
                store
                    .adelete(format!("id:{}", m.id).as_bytes().to_vec())
                    .await?;
            }
        }
        Ok(())
    }

    async fn list_role_permissions(&self, role_id: i64) -> anyhow::Result<Vec<i64>> {
        let store = self.store(CF_APOLLO_ROLE_PERMISSION);
        let all: Vec<apollo_role_permission::Model> = store.ascan_all().await?;
        Ok(all
            .into_iter()
            .filter(|m| m.role_id == role_id)
            .map(|m| m.permission_id)
            .collect())
    }

    async fn assign_role_to_user(
        &self,
        user_id: &str,
        role_id: i64,
        created_by: &str,
    ) -> anyhow::Result<()> {
        let store = self.store(CF_APOLLO_USER_ROLE);
        let now = Utc::now().naive_utc();
        let model = apollo_user_role::Model {
            is_deleted: false,
            deleted_at: 0,
            id: self.next_id(),
            user_id: user_id.to_string(),
            role_id,
            data_change_created_by: created_by.to_string(),
            data_change_created_time: now,
            data_change_last_modified_by: None,
            data_change_last_time: Some(now),
        };
        let key = format!("id:{}", model.id);
        store.aput(key.as_bytes().to_vec(), model.clone()).await?;
        Ok(())
    }

    async fn remove_role_from_user(&self, user_id: &str, role_id: i64) -> anyhow::Result<()> {
        let store = self.store(CF_APOLLO_USER_ROLE);
        let all: Vec<apollo_user_role::Model> = store.ascan_all().await?;
        for m in all {
            if m.user_id == user_id && m.role_id == role_id {
                store
                    .adelete(format!("id:{}", m.id).as_bytes().to_vec())
                    .await?;
            }
        }
        Ok(())
    }

    async fn list_role_users(&self, role_id: i64) -> anyhow::Result<Vec<String>> {
        let store = self.store(CF_APOLLO_USER_ROLE);
        let mut users: Vec<String> = store
            .scan_all::<apollo_user_role::Model>()?
            .into_iter()
            .filter(|m| m.role_id == role_id)
            .map(|m| m.user_id)
            .collect();
        users.sort();
        users.dedup();
        Ok(users)
    }

    async fn list_user_roles(&self, user_id: &str) -> anyhow::Result<Vec<apollo_role::Model>> {
        let ur_store = self.store(CF_APOLLO_USER_ROLE);
        let all_ur: Vec<apollo_user_role::Model> = ur_store.ascan_all().await?;
        let role_ids: Vec<i64> = all_ur
            .into_iter()
            .filter(|m| m.user_id == user_id)
            .map(|m| m.role_id)
            .collect();
        if role_ids.is_empty() {
            return Ok(vec![]);
        }
        let role_store = self.store(CF_APOLLO_ROLE);
        let all_roles: Vec<apollo_role::Model> = role_store.ascan_all().await?;
        Ok(all_roles
            .into_iter()
            .filter(|m| !m.is_deleted && role_ids.contains(&m.id))
            .collect())
    }

    async fn list_user_role_links(
        &self,
        user_id: &str,
    ) -> anyhow::Result<Vec<apollo_user_role::Model>> {
        let store = self.store(CF_APOLLO_USER_ROLE);
        Ok(store
            .scan_all::<apollo_user_role::Model>()?
            .into_iter()
            .filter(|link| link.user_id == user_id)
            .collect())
    }
}

#[async_trait]
impl UserPersistence for EmbeddedApolloPersistence {
    async fn create_user(&self, dto: UserDTO) -> anyhow::Result<apollo_users::Model> {
        let store = self.store(CF_APOLLO_USERS);
        if store
            .scan_all::<apollo_users::Model>()?
            .iter()
            .any(|m| m.username == dto.username)
        {
            anyhow::bail!("User already exists: {}", dto.username);
        }
        let now = Utc::now().naive_utc();
        let created_by = dto
            .data_change_created_by
            .clone()
            .unwrap_or_else(|| dto.username.clone());
        let model = apollo_users::Model {
            id: self.next_id(),
            username: dto.username,
            password: dto.password,
            email: dto.email.unwrap_or_default(),
            enabled: Some(dto.enabled),
            user_display_name: String::new(),
            data_change_created_by: created_by,
            data_change_created_time: now,
            data_change_last_modified_by: None,
            data_change_last_time: Some(now),
        };
        store
            .aput(model.username.as_bytes().to_vec(), model.clone())
            .await?;
        Ok(model)
    }

    async fn get_user(&self, username: &str) -> anyhow::Result<Option<apollo_users::Model>> {
        let store = self.store(CF_APOLLO_USERS);
        store
            .aget::<apollo_users::Model>(username.as_bytes().to_vec())
            .await
    }

    async fn list_users(&self) -> anyhow::Result<Vec<apollo_users::Model>> {
        let store = self.store(CF_APOLLO_USERS);
        store.scan_all::<apollo_users::Model>()
    }

    async fn update_user(
        &self,
        username: &str,
        dto: UserDTO,
    ) -> anyhow::Result<apollo_users::Model> {
        let store = self.store(CF_APOLLO_USERS);
        let mut model = store
            .aget::<apollo_users::Model>(username.as_bytes().to_vec())
            .await?
            .ok_or_else(|| anyhow::anyhow!("User not found: {}", username))?;

        // Upstream keeps `username` immutable: it is the account's natural key and
        // every user-role link references it.
        model.password = dto.password;
        if let Some(email) = dto.email {
            model.email = email;
        }
        model.enabled = Some(dto.enabled);
        model.data_change_last_modified_by = dto.data_change_created_by.clone();
        model.data_change_last_time = Some(Utc::now().naive_utc());

        store
            .aput(model.username.as_bytes().to_vec(), model.clone())
            .await?;
        Ok(model)
    }

    async fn delete_user(&self, username: &str) -> anyhow::Result<()> {
        let store = self.store(CF_APOLLO_USERS);
        // Dropping the role links keeps `list_user_roles` from returning roles
        // for an account that no longer exists.
        let ur_store = self.store(CF_APOLLO_USER_ROLE);
        let links: Vec<apollo_user_role::Model> = ur_store.ascan_all().await?;
        for link in links {
            if link.user_id == username {
                ur_store
                    .adelete(format!("id:{}", link.id).as_bytes().to_vec())
                    .await?;
            }
        }
        store.adelete(username.as_bytes().to_vec()).await?;
        Ok(())
    }
}

#[async_trait]
impl ConsumerRolePersistence for EmbeddedApolloPersistence {
    async fn assign_role_to_consumer(
        &self,
        consumer_id: i64,
        role_id: i64,
        created_by: &str,
    ) -> anyhow::Result<()> {
        let store = self.store(CF_APOLLO_CONSUMER_ROLE);
        let already = store
            .scan_all::<apollo_consumer_role::Model>()?
            .iter()
            .any(|m| m.consumer_id == consumer_id && m.role_id == role_id);
        if already {
            return Ok(());
        }
        let now = Utc::now().naive_utc();
        let model = apollo_consumer_role::Model {
            is_deleted: false,
            deleted_at: 0,
            id: self.next_id(),
            consumer_id,
            role_id,
            data_change_created_by: created_by.to_string(),
            data_change_created_time: now,
            data_change_last_modified_by: None,
            data_change_last_time: Some(now),
        };
        store
            .aput(
                format!("id:{}", model.id).as_bytes().to_vec(),
                model.clone(),
            )
            .await?;
        Ok(())
    }

    async fn remove_role_from_consumer(
        &self,
        consumer_id: i64,
        role_id: i64,
    ) -> anyhow::Result<()> {
        let store = self.store(CF_APOLLO_CONSUMER_ROLE);
        let all: Vec<apollo_consumer_role::Model> = store.ascan_all().await?;
        for m in all {
            if m.consumer_id == consumer_id && m.role_id == role_id {
                store
                    .adelete(format!("id:{}", m.id).as_bytes().to_vec())
                    .await?;
            }
        }
        Ok(())
    }

    async fn list_consumer_roles(
        &self,
        consumer_id: i64,
    ) -> anyhow::Result<Vec<apollo_role::Model>> {
        let cr_store = self.store(CF_APOLLO_CONSUMER_ROLE);
        let all_cr: Vec<apollo_consumer_role::Model> = cr_store.ascan_all().await?;
        let role_ids: Vec<i64> = all_cr
            .into_iter()
            .filter(|m| m.consumer_id == consumer_id)
            .map(|m| m.role_id)
            .collect();
        if role_ids.is_empty() {
            return Ok(vec![]);
        }
        let role_store = self.store(CF_APOLLO_ROLE);
        let all_roles: Vec<apollo_role::Model> = role_store.ascan_all().await?;
        Ok(all_roles
            .into_iter()
            .filter(|m| !m.is_deleted && role_ids.contains(&m.id))
            .collect())
    }

    async fn list_consumer_role_links(&self) -> anyhow::Result<Vec<apollo_consumer_role::Model>> {
        let store = self.store(CF_APOLLO_CONSUMER_ROLE);
        store.scan_all::<apollo_consumer_role::Model>()
    }

    async fn create_consumer_role(
        &self,
        dto: ConsumerRoleDTO,
    ) -> anyhow::Result<apollo_consumer_role::Model> {
        let store = self.store(CF_APOLLO_CONSUMER_ROLE);
        let now = Utc::now().naive_utc();
        let created_by = dto
            .data_change_created_by
            .clone()
            .unwrap_or_else(|| "admin".to_string());
        let model = apollo_consumer_role::Model {
            is_deleted: false,
            deleted_at: 0,
            id: self.next_id(),
            consumer_id: dto.consumer_id,
            role_id: dto.role_id,
            data_change_created_by: created_by,
            data_change_created_time: now,
            data_change_last_modified_by: None,
            data_change_last_time: Some(now),
        };
        store
            .aput(
                format!("id:{}", model.id).as_bytes().to_vec(),
                model.clone(),
            )
            .await?;
        Ok(model)
    }
}

#[async_trait]
impl FavoritePersistence for EmbeddedApolloPersistence {
    async fn create_favorite(&self, dto: FavoriteDTO) -> anyhow::Result<apollo_favorite::Model> {
        let store = self.store(CF_APOLLO_FAVORITE);
        let all: Vec<apollo_favorite::Model> = store.ascan_all().await?;
        if let Some(existing) = all
            .into_iter()
            .find(|m| m.user_id == dto.user_id && m.app_id == dto.app_id)
        {
            return Ok(existing);
        }
        let now = Utc::now().naive_utc();
        let created_by = dto
            .data_change_created_by
            .clone()
            .unwrap_or_else(|| dto.user_id.clone());
        let model = apollo_favorite::Model {
            is_deleted: false,
            deleted_at: 0,
            id: self.next_id(),
            user_id: dto.user_id,
            app_id: dto.app_id,
            position: dto.position.unwrap_or(10000),
            data_change_created_by: created_by,
            data_change_created_time: now,
            data_change_last_modified_by: None,
            data_change_last_time: Some(now),
        };
        let key = format!("id:{}", model.id);
        store.aput(key.as_bytes().to_vec(), model.clone()).await?;
        Ok(model)
    }

    async fn list_favorite_by_user(
        &self,
        user_id: &str,
    ) -> anyhow::Result<Vec<apollo_favorite::Model>> {
        let store = self.store(CF_APOLLO_FAVORITE);
        let mut all: Vec<apollo_favorite::Model> = store.ascan_all().await?;
        all.retain(|m| m.user_id == user_id);
        all.sort_by(|a, b| b.data_change_created_time.cmp(&a.data_change_created_time));
        Ok(all)
    }

    async fn delete_favorite(&self, id: i64, user_id: &str) -> anyhow::Result<()> {
        let store = self.store(CF_APOLLO_FAVORITE);
        let model = store
            .aget::<apollo_favorite::Model>(format!("id:{}", id).as_bytes().to_vec())
            .await?
            .ok_or_else(|| anyhow::anyhow!("Favorite not found: {}", id))?;
        if model.user_id != user_id {
            anyhow::bail!("Favorite not found: {}", id);
        }
        store
            .adelete(format!("id:{}", id).as_bytes().to_vec())
            .await?;
        Ok(())
    }
}

/// RocksDB key for a server config row. Upstream's natural key is
/// `(key, cluster, deleted_at)`; legacy batata rows were keyed by `key` alone
/// and are read through the `"default"` cluster fallback below.
fn server_config_row_key(cluster: &str, key: &str) -> Vec<u8> {
    format!("{}|{}", cluster, key).into_bytes()
}

#[async_trait]
impl ServerConfigPersistence for EmbeddedApolloPersistence {
    async fn get_server_config(
        &self,
        key: &str,
        cluster: &str,
    ) -> anyhow::Result<Option<apollo_server_config::Model>> {
        let store = self.store(CF_APOLLO_SERVER_CONFIG);
        if let Some(model) = store
            .aget::<apollo_server_config::Model>(server_config_row_key(cluster, key))
            .await?
            && !model.is_deleted
        {
            return Ok(Some(model));
        }
        // Backward compatibility for RocksDB rows written before `cluster` existed.
        if cluster == "default"
            && let Some(mut model) = store
                .aget::<apollo_server_config::Model>(key.as_bytes().to_vec())
                .await?
            && !model.is_deleted
        {
            if model.cluster.is_empty() {
                model.cluster = "default".to_string();
            }
            return Ok(Some(model));
        }
        Ok(None)
    }

    async fn list_server_config(&self) -> anyhow::Result<Vec<apollo_server_config::Model>> {
        let store = self.store(CF_APOLLO_SERVER_CONFIG);
        let mut all: Vec<apollo_server_config::Model> = store.ascan_all().await?;
        all.retain(|m| !m.is_deleted);
        for m in &mut all {
            if m.cluster.is_empty() {
                m.cluster = "default".to_string();
            }
        }
        all.sort_by(|a, b| a.key.cmp(&b.key).then(a.cluster.cmp(&b.cluster)));
        Ok(all)
    }

    async fn create_server_config(
        &self,
        dto: ServerConfigDTO,
    ) -> anyhow::Result<apollo_server_config::Model> {
        let store = self.store(CF_APOLLO_SERVER_CONFIG);
        let row_key = server_config_row_key(&dto.cluster, &dto.key);
        if store
            .aget::<apollo_server_config::Model>(row_key.clone())
            .await?
            .is_some()
        {
            anyhow::bail!("ServerConfig already exists: {}", dto.key);
        }
        let now = Utc::now().naive_utc();
        let created_by = dto.data_change_created_by.clone().unwrap_or_default();
        let model = apollo_server_config::Model {
            is_deleted: false,
            deleted_at: 0,
            id: self.next_id(),
            cluster: dto.cluster.clone(),
            key: dto.key.clone(),
            value: dto.value,
            comment: dto.comment,
            data_change_created_by: created_by,
            data_change_created_time: now,
            data_change_last_modified_by: None,
            data_change_last_time: Some(now),
        };
        store.aput(row_key, model.clone()).await?;
        Ok(model)
    }

    async fn update_server_config(
        &self,
        key: &str,
        cluster: &str,
        value: &str,
        operator: &str,
    ) -> anyhow::Result<()> {
        let store = self.store(CF_APOLLO_SERVER_CONFIG);
        let row_key = server_config_row_key(cluster, key);
        let mut model = self
            .get_server_config(key, cluster)
            .await?
            .ok_or_else(|| anyhow::anyhow!("ServerConfig not found: {}", key))?;
        let now = Utc::now().naive_utc();
        model.value = value.to_string();
        model.data_change_last_modified_by = Some(operator.to_string());
        model.data_change_last_time = Some(now);
        store.aput(row_key, model).await?;
        Ok(())
    }

    async fn delete_server_config(
        &self,
        key: &str,
        cluster: &str,
        _operator: &str,
    ) -> anyhow::Result<()> {
        let store = self.store(CF_APOLLO_SERVER_CONFIG);
        let row_key = server_config_row_key(cluster, key);
        let mut model = self
            .get_server_config(key, cluster)
            .await?
            .ok_or_else(|| anyhow::anyhow!("ServerConfig not found: {}", key))?;
        model.is_deleted = true;
        model.deleted_at = Utc::now().timestamp_millis();
        store.aput(row_key, model).await?;
        Ok(())
    }

    async fn create_or_update_server_config(
        &self,
        dto: ServerConfigDTO,
    ) -> anyhow::Result<apollo_server_config::Model> {
        let store = self.store(CF_APOLLO_SERVER_CONFIG);
        let row_key = server_config_row_key(&dto.cluster, &dto.key);
        let now = Utc::now().naive_utc();
        let operator = dto.data_change_created_by.clone().unwrap_or_default();
        if let Some(mut model) = self.get_server_config(&dto.key, &dto.cluster).await? {
            model.value = dto.value;
            model.comment = dto.comment;
            model.data_change_last_modified_by = Some(operator);
            model.data_change_last_time = Some(now);
            store.aput(row_key, model.clone()).await?;
            Ok(model)
        } else {
            let model = apollo_server_config::Model {
                is_deleted: false,
                deleted_at: 0,
                id: self.next_id(),
                cluster: dto.cluster.clone(),
                key: dto.key.clone(),
                value: dto.value,
                comment: dto.comment,
                data_change_created_by: operator,
                data_change_created_time: now,
                data_change_last_modified_by: None,
                data_change_last_time: Some(now),
            };
            store.aput(row_key, model.clone()).await?;
            Ok(model)
        }
    }
}

#[async_trait]
impl InstanceConfigPersistence for EmbeddedApolloPersistence {
    async fn create_or_update_instance_config(
        &self,
        dto: InstanceConfigDTO,
    ) -> anyhow::Result<apollo_instance_config::Model> {
        let store = self.store(CF_APOLLO_INSTANCE_CONFIG);
        let now = Utc::now().naive_utc();
        let created_by = dto
            .data_change_created_by
            .clone()
            .unwrap_or_else(|| "system".to_string());
        let config_app_id = dto
            .config_app_id
            .clone()
            .unwrap_or_else(|| "default".to_string());
        let release_delivery_time = dto
            .release_delivery_time
            .as_deref()
            .and_then(batata_common::datetime::parse_naive);
        let all: Vec<apollo_instance_config::Model> = store.ascan_all().await?;
        if let Some(mut model) = all.into_iter().find(|m| {
            m.instance_id == dto.instance_id
                && m.config_namespace_name == dto.config_namespace_name
                && m.config_app_id == config_app_id
        }) {
            model.release_key = dto.release_key;
            model.release_delivery_time = release_delivery_time;
            model.data_change_last_modified_by = Some(created_by);
            model.data_change_last_time = now;
            let key = format!("id:{}", model.id);
            store.aput(key.as_bytes().to_vec(), model.clone()).await?;
            return Ok(model);
        }
        let model = apollo_instance_config::Model {
            id: self.next_id(),
            instance_id: dto.instance_id,
            config_app_id,
            config_cluster_name: dto.config_cluster_name,
            config_namespace_name: dto.config_namespace_name,
            release_key: dto.release_key,
            release_delivery_time,
            data_change_created_by: created_by,
            data_change_created_time: now,
            data_change_last_modified_by: None,
            data_change_last_time: now,
        };
        let key = format!("id:{}", model.id);
        store.aput(key.as_bytes().to_vec(), model.clone()).await?;
        Ok(model)
    }

    async fn get_instance_config_by_instance(
        &self,
        instance_id: i64,
    ) -> anyhow::Result<Vec<apollo_instance_config::Model>> {
        let store = self.store(CF_APOLLO_INSTANCE_CONFIG);
        let mut all: Vec<apollo_instance_config::Model> = store.ascan_all().await?;
        all.retain(|m| m.instance_id == Some(instance_id));
        all.sort_by(|a, b| b.data_change_last_time.cmp(&a.data_change_last_time));
        Ok(all)
    }

    async fn list_instance_config_by_app_cluster(
        &self,
        app_id: &str,
        cluster_name: &str,
        namespace_name: &str,
    ) -> anyhow::Result<Vec<apollo_instance_config::Model>> {
        let store = self.store(CF_APOLLO_INSTANCE_CONFIG);
        let mut all: Vec<apollo_instance_config::Model> = store.ascan_all().await?;
        all.retain(|m| {
            m.config_app_id == app_id
                && m.config_cluster_name == cluster_name
                && m.config_namespace_name == namespace_name
        });
        all.sort_by(|a, b| b.data_change_last_time.cmp(&a.data_change_last_time));
        Ok(all)
    }

    async fn delete_instance_config_by_instance(&self, instance_id: i64) -> anyhow::Result<()> {
        let store = self.store(CF_APOLLO_INSTANCE_CONFIG);
        let all: Vec<apollo_instance_config::Model> = store.ascan_all().await?;
        for m in all {
            if m.instance_id == Some(instance_id) {
                store
                    .adelete(format!("id:{}", m.id).as_bytes().to_vec())
                    .await?;
            }
        }
        Ok(())
    }

    async fn list_instance_config_paged(
        &self,
        app_id: &str,
        cluster_name: &str,
        namespace_name: &str,
        config_app_id: Option<&str>,
        page: u64,
        size: u64,
    ) -> anyhow::Result<(Vec<apollo_instance_config::Model>, u64)> {
        let store = self.store(CF_APOLLO_INSTANCE_CONFIG);
        let mut all: Vec<apollo_instance_config::Model> = store.ascan_all().await?;
        all.retain(|m| {
            m.config_app_id == app_id
                && m.config_cluster_name == cluster_name
                && m.config_namespace_name == namespace_name
                && config_app_id.is_none_or(|c| m.config_app_id == c)
        });
        all.sort_by(|a, b| b.data_change_last_time.cmp(&a.data_change_last_time));
        let total = all.len() as u64;
        let page = page.max(1);
        let size = size.max(1);
        let start = ((page - 1) * size) as usize;
        let page_items = if start >= all.len() {
            Vec::new()
        } else {
            all.into_iter().skip(start).take(size as usize).collect()
        };
        Ok((page_items, total))
    }

    async fn count_instance_config(
        &self,
        app_id: &str,
        cluster_name: &str,
        namespace_name: &str,
    ) -> anyhow::Result<u64> {
        let store = self.store(CF_APOLLO_INSTANCE_CONFIG);
        let all: Vec<apollo_instance_config::Model> = store.ascan_all().await?;
        Ok(all
            .into_iter()
            .filter(|m| {
                m.config_app_id == app_id
                    && m.config_cluster_name == cluster_name
                    && m.config_namespace_name == namespace_name
            })
            .count() as u64)
    }

    async fn list_instance_config_by_release_keys(
        &self,
        release_keys: &[String],
    ) -> anyhow::Result<Vec<apollo_instance_config::Model>> {
        let store = self.store(CF_APOLLO_INSTANCE_CONFIG);
        let mut all: Vec<apollo_instance_config::Model> =
            store.scan_all::<apollo_instance_config::Model>()?;
        all.retain(|m| release_keys.iter().any(|r| r == &m.release_key));
        all.sort_by(|a, b| b.data_change_last_time.cmp(&a.data_change_last_time));
        Ok(all)
    }

    async fn list_instance_config_by_release_keys_not_in(
        &self,
        app_id: &str,
        cluster_name: &str,
        namespace_name: &str,
        release_keys: &[String],
    ) -> anyhow::Result<Vec<apollo_instance_config::Model>> {
        let store = self.store(CF_APOLLO_INSTANCE_CONFIG);
        let mut all: Vec<apollo_instance_config::Model> =
            store.scan_all::<apollo_instance_config::Model>()?;
        all.retain(|m| {
            m.config_app_id == app_id
                && m.config_cluster_name == cluster_name
                && m.config_namespace_name == namespace_name
                && !release_keys.iter().any(|r| r == &m.release_key)
        });
        all.sort_by(|a, b| b.data_change_last_time.cmp(&a.data_change_last_time));
        Ok(all)
    }
}

#[async_trait]
impl ReleaseHistoryPersistence for EmbeddedApolloPersistence {
    async fn find_release_history(
        &self,
        app_id: &str,
        cluster_name: &str,
        namespace_name: &str,
        page: u64,
        size: u64,
    ) -> anyhow::Result<(Vec<apollo_release_history::Model>, u64)> {
        let store = self.store(CF_APOLLO_RELEASE_HISTORY);
        let mut all: Vec<apollo_release_history::Model> = store.ascan_all().await?;
        all.retain(|m| {
            m.app_id == app_id
                && m.cluster_name == cluster_name
                && m.namespace_name == namespace_name
                && !m.is_deleted
        });
        all.sort_by(|a, b| b.data_change_created_time.cmp(&a.data_change_created_time));
        let total = all.len() as u64;
        let page = page.max(1);
        let size = size.max(1);
        let start = ((page - 1) * size) as usize;
        let page_items = if start >= all.len() {
            Vec::new()
        } else {
            all.into_iter().skip(start).take(size as usize).collect()
        };
        Ok((page_items, total))
    }

    async fn record_release_history(
        &self,
        app_id: &str,
        cluster_name: &str,
        namespace_name: &str,
        branch_name: &str,
        release_id: i64,
        previous_release_id: i64,
        operation: i32,
        operation_context: &str,
        operator: &str,
    ) -> anyhow::Result<apollo_release_history::Model> {
        let store = self.store(CF_APOLLO_RELEASE_HISTORY);
        let now = Utc::now().naive_utc();
        let model = apollo_release_history::Model {
            id: self.next_id(),
            app_id: app_id.to_string(),
            cluster_name: cluster_name.to_string(),
            namespace_name: namespace_name.to_string(),
            branch_name: branch_name.to_string(),
            release_id,
            previous_release_id,
            operation,
            operation_context: operation_context.to_string(),
            is_deleted: false,
            deleted_at: 0,
            data_change_created_by: operator.to_string(),
            data_change_created_time: now,
            data_change_last_modified_by: Some(operator.to_string()),
            data_change_last_time: Some(now),
        };
        let key = format!("id:{}", model.id);
        store.aput(key.as_bytes().to_vec(), model.clone()).await?;
        Ok(model)
    }
}

#[async_trait]
impl ConsumerTokenPersistence for EmbeddedApolloPersistence {
    async fn create_consumer_token(
        &self,
        consumer_id: i64,
        created_by: &str,
    ) -> anyhow::Result<apollo_consumer_token::Model> {
        let store = self.store(CF_APOLLO_CONSUMER_TOKEN);
        let now = Utc::now().naive_utc();
        // Upstream ConsumerTokenService.createToken: "{consumerId}-{uuid}".
        let token = crate::auth::consumer_auth::generate_consumer_token(consumer_id);
        let model = apollo_consumer_token::Model {
            is_deleted: false,
            deleted_at: 0,
            id: self.next_id(),
            consumer_id,
            token,
            expires: None,
            rate_limit: 0,
            data_change_created_by: created_by.to_string(),
            data_change_created_time: now,
            data_change_last_modified_by: None,
            data_change_last_time: Some(now),
        };
        store
            .aput(
                format!("id:{}", model.id).as_bytes().to_vec(),
                model.clone(),
            )
            .await?;
        Ok(model)
    }

    async fn list_tokens_by_consumer(
        &self,
        consumer_id: i64,
    ) -> anyhow::Result<Vec<apollo_consumer_token::Model>> {
        let store = self.store(CF_APOLLO_CONSUMER_TOKEN);
        let all: Vec<apollo_consumer_token::Model> = store.ascan_all().await?;
        Ok(all
            .into_iter()
            .filter(|m| m.consumer_id == consumer_id)
            .collect())
    }

    async fn delete_consumer_token(&self, id: i64) -> anyhow::Result<()> {
        let store = self.store(CF_APOLLO_CONSUMER_TOKEN);
        store
            .adelete(format!("id:{}", id).as_bytes().to_vec())
            .await?;
        Ok(())
    }

    async fn get_consumer_token_by_token(
        &self,
        token: &str,
    ) -> anyhow::Result<Option<apollo_consumer_token::Model>> {
        let store = self.store(CF_APOLLO_CONSUMER_TOKEN);
        let all: Vec<apollo_consumer_token::Model> = store.ascan_all().await?;
        let token_bytes = token.as_bytes();
        Ok(all
            .into_iter()
            .find(|m| bool::from(m.token.as_bytes().ct_eq(token_bytes))))
    }
}

#[async_trait]
impl UserTokenPersistence for EmbeddedApolloPersistence {
    async fn create_user_token(
        &self,
        user_id: &str,
        name: &str,
        token_prefix: &str,
        token_hash: &str,
        scopes: Option<&str>,
        rate_limit: i32,
        expires: batata_common::datetime::DateTimeUtc,
        created_by: &str,
    ) -> anyhow::Result<apollo_user_token::Model> {
        let store = self.store(CF_APOLLO_USER_TOKEN);
        let now = Utc::now().naive_utc();
        let model = apollo_user_token::Model {
            id: self.next_id(),
            user_id: user_id.to_string(),
            name: name.to_string(),
            token_prefix: token_prefix.to_string(),
            token_hash: token_hash.to_string(),
            scopes: scopes.map(|s| s.to_string()),
            rate_limit,
            expires: expires.naive_utc(),
            last_used_time: None,
            last_used_ip: None,
            last_used_user_agent: None,
            revoked_at: None,
            revoked_by: None,
            is_deleted: false,
            deleted_at: 0,
            data_change_created_by: created_by.to_string(),
            data_change_created_time: now,
            data_change_last_modified_by: None,
            data_change_last_time: Some(now),
        };
        store
            .aput(
                format!("prefix:{}", token_prefix).as_bytes().to_vec(),
                model.clone(),
            )
            .await?;
        Ok(model)
    }

    async fn touch_user_token(
        &self,
        id: i64,
        last_used_time: batata_common::datetime::NaiveDateTime,
        last_used_ip: Option<&str>,
        last_used_user_agent: Option<&str>,
        operator: &str,
    ) -> anyhow::Result<()> {
        let store = self.store(CF_APOLLO_USER_TOKEN);
        let mut model = store
            .scan_all::<apollo_user_token::Model>()?
            .into_iter()
            .find(|m| m.id == id)
            .ok_or_else(|| anyhow::anyhow!("User token not found: {}", id))?;
        model.last_used_time = Some(last_used_time);
        model.last_used_ip = last_used_ip.map(str::to_string);
        model.last_used_user_agent = last_used_user_agent.map(str::to_string);
        model.data_change_last_modified_by = Some(operator.to_string());
        model.data_change_last_time = Some(last_used_time);
        store
            .aput(
                format!("prefix:{}", model.token_prefix).as_bytes().to_vec(),
                model.clone(),
            )
            .await?;
        Ok(())
    }

    async fn get_user_token_by_prefix(
        &self,
        token_prefix: &str,
    ) -> anyhow::Result<Option<apollo_user_token::Model>> {
        let store = self.store(CF_APOLLO_USER_TOKEN);
        Ok(store
            .aget::<apollo_user_token::Model>(
                format!("prefix:{}", token_prefix).as_bytes().to_vec(),
            )
            .await?
            .filter(|m| !m.is_deleted))
    }

    async fn list_user_tokens(
        &self,
        user_id: &str,
    ) -> anyhow::Result<Vec<apollo_user_token::Model>> {
        let store = self.store(CF_APOLLO_USER_TOKEN);
        let all: Vec<apollo_user_token::Model> = store.ascan_all().await?;
        Ok(all
            .into_iter()
            .filter(|m| m.user_id == user_id && !m.is_deleted)
            .collect())
    }

    async fn revoke_user_token(&self, id: i64, operator: &str) -> anyhow::Result<()> {
        let store = self.store(CF_APOLLO_USER_TOKEN);
        let mut model = store
            .scan_all::<apollo_user_token::Model>()?
            .into_iter()
            .find(|m| m.id == id)
            .ok_or_else(|| anyhow::anyhow!("User token not found: {}", id))?;
        if model.revoked_at.is_none() {
            model.revoked_at = Some(Utc::now().naive_utc());
            model.revoked_by = Some(operator.to_string());
            model.data_change_last_modified_by = Some(operator.to_string());
            model.data_change_last_time = Some(Utc::now().naive_utc());
        }
        store
            .aput(
                format!("prefix:{}", model.token_prefix).as_bytes().to_vec(),
                model.clone(),
            )
            .await?;
        Ok(())
    }

    async fn delete_user_token(&self, id: i64) -> anyhow::Result<()> {
        let store = self.store(CF_APOLLO_USER_TOKEN);
        let mut model = store
            .scan_all::<apollo_user_token::Model>()?
            .into_iter()
            .find(|m| m.id == id)
            .ok_or_else(|| anyhow::anyhow!("User token not found: {}", id))?;
        model.is_deleted = true;
        model.deleted_at = Utc::now().timestamp_millis();
        store
            .aput(
                format!("prefix:{}", model.token_prefix).as_bytes().to_vec(),
                model.clone(),
            )
            .await?;
        Ok(())
    }
}

#[async_trait]
impl AuthorityPersistence for EmbeddedApolloPersistence {
    async fn list_authorities(&self, username: &str) -> anyhow::Result<Vec<String>> {
        let store = self.store(CF_APOLLO_AUTHORITIES);
        let mut all: Vec<apollo_authorities::Model> = store.ascan_all().await?;
        all.retain(|m| m.username == username);
        all.sort_by(|a, b| a.authority.cmp(&b.authority));
        Ok(all.into_iter().map(|m| m.authority).collect())
    }

    async fn has_authority(&self, username: &str, authority: &str) -> anyhow::Result<bool> {
        let store = self.store(CF_APOLLO_AUTHORITIES);
        Ok(store
            .aget::<apollo_authorities::Model>(
                format!("{}:{}", username, authority).as_bytes().to_vec(),
            )
            .await?
            .is_some())
    }

    async fn assign_authority(
        &self,
        username: &str,
        authority: &str,
    ) -> anyhow::Result<apollo_authorities::Model> {
        let store = self.store(CF_APOLLO_AUTHORITIES);
        let key = format!("{}:{}", username, authority);
        if let Some(existing) = store
            .aget::<apollo_authorities::Model>(key.as_bytes().to_vec())
            .await?
        {
            return Ok(existing);
        }
        let model = apollo_authorities::Model {
            id: self.next_id(),
            username: username.to_string(),
            authority: authority.to_string(),
        };
        store.aput(key.as_bytes().to_vec(), model.clone()).await?;
        Ok(model)
    }

    async fn remove_authority(&self, username: &str, authority: &str) -> anyhow::Result<()> {
        let store = self.store(CF_APOLLO_AUTHORITIES);
        store
            .adelete(format!("{}:{}", username, authority).as_bytes().to_vec())
            .await?;
        Ok(())
    }
}

#[async_trait]
impl AuditLogPersistence for EmbeddedApolloPersistence {
    async fn create_audit_log(&self, dto: NewAuditLog) -> anyhow::Result<apollo_audit_log::Model> {
        let store = self.store(CF_APOLLO_AUDIT_LOG);
        let now = Utc::now().naive_utc();
        let id = self.next_id();
        let span_id = if dto.span_id.is_empty() {
            format!("span-{}", id)
        } else {
            dto.span_id
        };
        let model = apollo_audit_log::Model {
            id,
            trace_id: dto.trace_id,
            span_id,
            parent_span_id: dto.parent_span_id,
            follows_from_span_id: dto.follows_from_span_id,
            operator: dto.operator,
            op_type: dto.op_type,
            op_name: dto.op_name,
            description: dto.description,
            is_deleted: false,
            deleted_at: 0,
            data_change_created_by: Some(dto.created_by.unwrap_or_else(|| "system".to_string())),
            data_change_created_time: now,
            data_change_last_modified_by: "system".to_string(),
            data_change_last_time: now,
        };
        store
            .aput(format!("id:{}", id).as_bytes().to_vec(), model.clone())
            .await?;
        Ok(model)
    }

    async fn create_data_influence(
        &self,
        dto: NewAuditLogDataInfluence,
    ) -> anyhow::Result<apollo_audit_log_data_influence::Model> {
        let store = self.store(CF_APOLLO_AUDIT_LOG_DATA_INFLUENCE);
        let now = Utc::now().naive_utc();
        let id = self.next_id();
        let model = apollo_audit_log_data_influence::Model {
            id,
            span_id: dto.span_id,
            influence_entity_id: dto.entity_id,
            influence_entity_name: dto.entity_name,
            field_name: dto.field_name,
            field_old_value: dto.old_value,
            field_new_value: dto.new_value,
            is_deleted: false,
            deleted_at: 0,
            data_change_created_by: Some(dto.created_by.unwrap_or_else(|| "system".to_string())),
            data_change_created_time: now,
            data_change_last_modified_by: "system".to_string(),
            data_change_last_time: now,
        };
        store
            .aput(format!("id:{}", id).as_bytes().to_vec(), model.clone())
            .await?;
        Ok(model)
    }

    async fn list_audit_logs(
        &self,
        op_name: Option<&str>,
        operator: Option<&str>,
        trace_id: Option<&str>,
        query: Option<&str>,
        page: u64,
        size: u64,
    ) -> anyhow::Result<(Vec<apollo_audit_log::Model>, u64)> {
        let store = self.store(CF_APOLLO_AUDIT_LOG);
        let mut all: Vec<apollo_audit_log::Model> = store.ascan_all().await?;
        all.retain(|m| !m.is_deleted);
        if let Some(value) = op_name {
            all.retain(|m| m.op_name == value);
        }
        if let Some(value) = operator {
            all.retain(|m| m.operator == value);
        }
        if let Some(value) = trace_id {
            all.retain(|m| m.trace_id == value);
        }
        if let Some(value) = query {
            let needle = value.to_lowercase();
            all.retain(|m| {
                m.operator.to_lowercase().contains(&needle)
                    || m.op_name.to_lowercase().contains(&needle)
                    || m.description
                        .as_deref()
                        .is_some_and(|d| d.to_lowercase().contains(&needle))
            });
        }
        // Mirrors upstream `Sort.by(DESC, "dataChangeCreatedTime", "id")`:
        // without the id tie-break, rows sharing a timestamp can change
        // position between pages.
        all.sort_by(|a, b| {
            b.data_change_created_time
                .cmp(&a.data_change_created_time)
                .then_with(|| b.id.cmp(&a.id))
        });
        let total = all.len() as u64;
        let page = page.max(1);
        let size = size.max(1);
        let start = ((page - 1) * size) as usize;
        let page_items = if start >= all.len() {
            Vec::new()
        } else {
            all.into_iter().skip(start).take(size as usize).collect()
        };
        Ok((page_items, total))
    }

    async fn list_influences(
        &self,
        span_ids: &[String],
    ) -> anyhow::Result<Vec<apollo_audit_log_data_influence::Model>> {
        let store = self.store(CF_APOLLO_AUDIT_LOG_DATA_INFLUENCE);
        let mut all: Vec<apollo_audit_log_data_influence::Model> = store.ascan_all().await?;
        all.retain(|m| !m.is_deleted && span_ids.contains(&m.span_id));
        all.sort_by(|a, b| b.data_change_created_time.cmp(&a.data_change_created_time));
        Ok(all)
    }
}

#[async_trait]
impl ConsumerAuditPersistence for EmbeddedApolloPersistence {
    async fn create_consumer_audit(
        &self,
        dto: NewConsumerAudit,
    ) -> anyhow::Result<apollo_consumer_audit::Model> {
        let store = self.store(CF_APOLLO_CONSUMER_AUDIT);
        let now = Utc::now().naive_utc();
        let id = self.next_id();
        let created_by = if dto.op_by.is_empty() {
            "system".to_string()
        } else {
            dto.op_by.clone()
        };
        let model = apollo_consumer_audit::Model {
            id,
            consumer_id: Some(dto.consumer_id),
            method: "POST".to_string(),
            uri: String::new(),
            op_name: dto.op_name,
            op_time: now,
            op_by: dto.op_by,
            data_change_created_by: created_by,
            data_change_created_time: now,
            data_change_last_modified_by: None,
            data_change_last_time: Some(now),
        };
        store
            .aput(format!("id:{}", id).as_bytes().to_vec(), model.clone())
            .await?;
        Ok(model)
    }

    async fn list_consumer_audits(
        &self,
        consumer_id: i64,
    ) -> anyhow::Result<Vec<apollo_consumer_audit::Model>> {
        let store = self.store(CF_APOLLO_CONSUMER_AUDIT);
        let mut all: Vec<apollo_consumer_audit::Model> = store.ascan_all().await?;
        all.retain(|m| m.consumer_id == Some(consumer_id));
        all.sort_by(|a, b| b.op_time.cmp(&a.op_time));
        Ok(all)
    }
}

#[async_trait]
impl UserTokenAuditPersistence for EmbeddedApolloPersistence {
    async fn create_user_token_audit(
        &self,
        dto: NewUserTokenAudit,
    ) -> anyhow::Result<apollo_user_token_audit::Model> {
        let store = self.store(CF_APOLLO_USER_TOKEN_AUDIT);
        let now = Utc::now().naive_utc();
        let id = self.next_id();
        let model = apollo_user_token_audit::Model {
            id,
            token_id: dto.token_id,
            user_id: dto.user_id,
            uri: dto.uri,
            method: dto.method,
            data_change_created_time: now,
            data_change_last_time: now,
        };
        store
            .aput(format!("id:{}", id).as_bytes().to_vec(), model.clone())
            .await?;
        Ok(model)
    }

    async fn list_user_token_audits(
        &self,
        token_id: i64,
    ) -> anyhow::Result<Vec<apollo_user_token_audit::Model>> {
        let store = self.store(CF_APOLLO_USER_TOKEN_AUDIT);
        let mut all: Vec<apollo_user_token_audit::Model> = store.ascan_all().await?;
        all.retain(|m| m.token_id == Some(token_id));
        all.sort_by(|a, b| b.data_change_created_time.cmp(&a.data_change_created_time));
        Ok(all)
    }

    async fn list_user_token_audits_by_user(
        &self,
        user_id: &str,
    ) -> anyhow::Result<Vec<apollo_user_token_audit::Model>> {
        let store = self.store(CF_APOLLO_USER_TOKEN_AUDIT);
        let mut all: Vec<apollo_user_token_audit::Model> = store.ascan_all().await?;
        all.retain(|m| m.user_id == user_id);
        all.sort_by(|a, b| b.data_change_created_time.cmp(&a.data_change_created_time));
        Ok(all)
    }
}
