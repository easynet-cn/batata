//! SQL (SeaORM) implementations of the Apollo portal/admin persistence traits.
//!
//! These relocate the raw `sea_orm` queries that previously lived inside the
//! services, returning the `Model` so the services keep their `model_to_dto`
//! conversions. Mirrors the embedded (RocksDB) behavior in `embedded/portal.rs`.

use async_trait::async_trait;
use sea_orm::sea_query::{ExprTrait, OnConflict};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder, Set,
    TryInsert,
};

use crate::api::dto::{NewAuditLog, NewAuditLogDataInfluence, NewConsumerAudit, NewUserTokenAudit};
use crate::entity::{
    apollo_app_namespace, apollo_audit, apollo_audit_log, apollo_audit_log_data_influence,
    apollo_authorities, apollo_consumer, apollo_consumer_audit, apollo_consumer_role,
    apollo_consumer_token, apollo_favorite, apollo_instance_config, apollo_permission,
    apollo_release_history, apollo_role, apollo_role_permission, apollo_server_config,
    apollo_user_role, apollo_user_token, apollo_user_token_audit, apollo_users,
};
use crate::persistence::sql::SqlApolloPersistence;
use crate::persistence::traits::{
    AppNamespacePersistence, AuditLogPersistence, AuditPersistence, AuthorityPersistence,
    ConsumerAuditPersistence, ConsumerPersistence, ConsumerRolePersistence,
    ConsumerTokenPersistence, FavoritePersistence, InstanceConfigPersistence,
    PermissionPersistence, ReleaseHistoryPersistence, RolePersistence, ServerConfigPersistence,
    UserPersistence, UserTokenAuditPersistence, UserTokenPersistence,
};
use batata_common::datetime::{DateTimeExt, NaiveDateTimeExt, Utc};

/// Inserts a bootstrap row, treating a unique-key conflict as a normal no-op.
///
/// SeaORM 2 maps `ON CONFLICT DO NOTHING` to a MySQL polyfill with `id = id`;
/// using `OnConflict::do_nothing()` with explicit columns would emit the
/// invalid `ON DUPLICATE KEY IGNORE` instead.
fn insert_if_absent<A, I>(active_model: A, columns: I) -> TryInsert<A>
where
    A: ActiveModelTrait,
    I: IntoIterator<Item = <A::Entity as EntityTrait>::Column>,
{
    <A::Entity as EntityTrait>::insert(active_model).on_conflict_do_nothing_on(columns)
}

#[async_trait]
impl AppNamespacePersistence for SqlApolloPersistence {
    async fn create_app_namespace(
        &self,
        dto: crate::api::dto::AppNamespaceDTO,
    ) -> anyhow::Result<apollo_app_namespace::Model> {
        let db = &self.db;
        let existing = apollo_app_namespace::Entity::find()
            .filter(apollo_app_namespace::Column::AppId.eq(&dto.app_id))
            .filter(apollo_app_namespace::Column::Name.eq(&dto.name))
            .filter(apollo_app_namespace::Column::IsDeleted.eq(false))
            .one(db)
            .await?;
        if existing.is_some() {
            anyhow::bail!("AppNamespace already exists: {}/{}", dto.app_id, dto.name);
        }
        let now = Utc::now().naive_utc();
        let created_by = dto
            .data_change_created_by
            .clone()
            .unwrap_or_else(|| "admin".to_string());
        let active_model = apollo_app_namespace::ActiveModel {
            app_id: Set(dto.app_id),
            name: Set(dto.name),
            format: Set(dto.format),
            is_public: Set(dto.is_public),
            comment: Set(dto.comment),
            is_deleted: Set(false),
            deleted_at: Set(0),
            data_change_created_by: Set(created_by.clone()),
            data_change_created_time: Set(now),
            data_change_last_modified_by: Set(Some(created_by)),
            data_change_last_time: Set(Some(now)),
            ..Default::default()
        };
        Ok(active_model.insert(db).await?)
    }

    async fn get_app_namespace(
        &self,
        app_id: &str,
        name: &str,
    ) -> anyhow::Result<Option<apollo_app_namespace::Model>> {
        let db = &self.db;
        Ok(apollo_app_namespace::Entity::find()
            .filter(apollo_app_namespace::Column::AppId.eq(app_id))
            .filter(apollo_app_namespace::Column::Name.eq(name))
            .filter(apollo_app_namespace::Column::IsDeleted.eq(false))
            .one(db)
            .await?)
    }

    async fn list_app_namespace_by_app(
        &self,
        app_id: &str,
    ) -> anyhow::Result<Vec<apollo_app_namespace::Model>> {
        let db = &self.db;
        Ok(apollo_app_namespace::Entity::find()
            .filter(apollo_app_namespace::Column::AppId.eq(app_id))
            .filter(apollo_app_namespace::Column::IsDeleted.eq(false))
            .order_by_desc(apollo_app_namespace::Column::DataChangeCreatedTime)
            .all(db)
            .await?)
    }

    async fn list_public_app_namespace(&self) -> anyhow::Result<Vec<apollo_app_namespace::Model>> {
        let db = &self.db;
        Ok(apollo_app_namespace::Entity::find()
            .filter(apollo_app_namespace::Column::IsPublic.eq(true))
            .filter(apollo_app_namespace::Column::IsDeleted.eq(false))
            .order_by_desc(apollo_app_namespace::Column::DataChangeCreatedTime)
            .all(db)
            .await?)
    }

    async fn delete_app_namespace(
        &self,
        app_id: &str,
        name: &str,
        operator: &str,
    ) -> anyhow::Result<()> {
        let db = &self.db;
        let model = apollo_app_namespace::Entity::find()
            .filter(apollo_app_namespace::Column::AppId.eq(app_id))
            .filter(apollo_app_namespace::Column::Name.eq(name))
            .filter(apollo_app_namespace::Column::IsDeleted.eq(false))
            .one(db)
            .await?
            .ok_or_else(|| anyhow::anyhow!("AppNamespace not found: {}/{}", app_id, name))?;
        let now = Utc::now().naive_utc();
        let mut active_model: apollo_app_namespace::ActiveModel = model.into();
        active_model.is_deleted = Set(true);
        active_model.deleted_at = Set(now.and_utc().timestamp_millis());
        active_model.data_change_last_modified_by = Set(Some(operator.to_string()));
        active_model.data_change_last_time = Set(Some(now));
        active_model.update(db).await?;
        Ok(())
    }
}

#[async_trait]
impl AuditPersistence for SqlApolloPersistence {
    async fn create_audit(
        &self,
        dto: crate::api::dto::AuditDTO,
    ) -> anyhow::Result<apollo_audit::Model> {
        let db = &self.db;
        let now = Utc::now().naive_utc();
        let created_by = dto
            .data_change_created_by
            .clone()
            .unwrap_or_else(|| "system".to_string());
        let active_model = apollo_audit::ActiveModel {
            audit_key: Set(dto.audit_key),
            entity_name: Set(dto.entity_name),
            entity_id: Set(dto.entity_id.parse::<i64>().ok()),
            comment: Set(dto.comment),
            op_name: Set(dto.op_name),
            op_time: Set(now),
            op_by: Set(dto.op_by),
            op_client_ip: Set(dto.op_client_ip),
            detail: Set(dto.detail),
            data_change_created_by: Set(created_by),
            data_change_created_time: Set(now),
            data_change_last_modified_by: Set(None),
            data_change_last_time: Set(Some(now)),
            ..Default::default()
        };
        Ok(active_model.insert(db).await?)
    }

    async fn list_audit(
        &self,
        page: u64,
        size: u64,
    ) -> anyhow::Result<(Vec<apollo_audit::Model>, u64)> {
        let db = &self.db;
        let mut models = apollo_audit::Entity::find()
            .order_by_desc(apollo_audit::Column::OpTime)
            .all(db)
            .await?;
        let total = models.len() as u64;
        let page = if page == 0 { 1 } else { page };
        let size = if size == 0 { 1 } else { size };
        let start = ((page - 1) * size) as usize;
        let page_items = if start >= models.len() {
            Vec::new()
        } else {
            models.drain(start..).take(size as usize).collect()
        };
        Ok((page_items, total))
    }

    async fn list_audit_by_entity(
        &self,
        entity_name: &str,
        entity_id: &str,
    ) -> anyhow::Result<Vec<apollo_audit::Model>> {
        let db = &self.db;
        Ok(apollo_audit::Entity::find()
            .filter(apollo_audit::Column::EntityName.eq(entity_name))
            .filter(apollo_audit::Column::EntityId.eq(entity_id.parse::<i64>().ok()))
            .order_by_desc(apollo_audit::Column::OpTime)
            .all(db)
            .await?)
    }
}

#[async_trait]
impl ConsumerPersistence for SqlApolloPersistence {
    async fn create_consumer(
        &self,
        dto: crate::api::dto::ConsumerDTO,
    ) -> anyhow::Result<apollo_consumer::Model> {
        let db = &self.db;
        let now = Utc::now().naive_utc();
        let created_by = dto
            .data_change_created_by
            .clone()
            .unwrap_or_else(|| "admin".to_string());
        let active_model = apollo_consumer::ActiveModel {
            app_id: Set(dto.app_id),
            name: Set(dto.name),
            org_id: Set(dto.org_id),
            org_name: Set(dto.org_name),
            owner_name: Set(dto.owner_name),
            owner_email: Set(dto.owner_email),
            data_change_created_by: Set(created_by),
            data_change_created_time: Set(now),
            data_change_last_modified_by: Set(None),
            data_change_last_time: Set(Some(now)),
            ..Default::default()
        };
        Ok(active_model.insert(db).await?)
    }

    async fn get_consumer(&self, id: i64) -> anyhow::Result<Option<apollo_consumer::Model>> {
        Ok(apollo_consumer::Entity::find_by_id(id)
            .one(&self.db)
            .await?)
    }

    async fn get_consumer_by_app(
        &self,
        app_id: &str,
    ) -> anyhow::Result<Option<apollo_consumer::Model>> {
        Ok(apollo_consumer::Entity::find()
            .filter(apollo_consumer::Column::AppId.eq(app_id))
            .one(&self.db)
            .await?)
    }

    async fn list_consumers(&self) -> anyhow::Result<Vec<apollo_consumer::Model>> {
        Ok(apollo_consumer::Entity::find().all(&self.db).await?)
    }
}

#[async_trait]
impl PermissionPersistence for SqlApolloPersistence {
    async fn create_permission(
        &self,
        permission_type: &str,
        target_id: &str,
        created_by: &str,
    ) -> anyhow::Result<apollo_permission::Model> {
        let db = &self.db;
        let now = Utc::now().naive_utc();
        let active_model = apollo_permission::ActiveModel {
            permission_type: Set(permission_type.to_string()),
            target_id: Set(target_id.to_string()),
            data_change_created_by: Set(created_by.to_string()),
            data_change_created_time: Set(now),
            data_change_last_modified_by: Set(None),
            data_change_last_time: Set(Some(now)),
            ..Default::default()
        };
        Ok(active_model.insert(db).await?)
    }

    async fn ensure_permission(
        &self,
        permission_type: &str,
        target_id: &str,
        created_by: &str,
    ) -> anyhow::Result<apollo_permission::Model> {
        let db = &self.db;
        let now = Utc::now().naive_utc();
        let active_model = apollo_permission::ActiveModel {
            permission_type: Set(permission_type.to_string()),
            target_id: Set(target_id.to_string()),
            data_change_created_by: Set(created_by.to_string()),
            data_change_created_time: Set(now),
            data_change_last_modified_by: Set(None),
            data_change_last_time: Set(Some(now)),
            ..Default::default()
        };
        // Cluster nodes bootstrap concurrently against one SQL schema. The
        // unique index decides the winner; the loser simply re-reads it.
        // `on_conflict_do_nothing_on` keeps the MySQL polyfill valid and
        // treats "no row inserted" as a normal outcome instead of an error.
        let _ = insert_if_absent(
            active_model,
            [
                apollo_permission::Column::TargetId,
                apollo_permission::Column::PermissionType,
                apollo_permission::Column::DeletedAt,
            ],
        )
        .exec_without_returning(db)
        .await?;
        self.list_permission_by_target(target_id)
            .await?
            .into_iter()
            .find(|row| row.permission_type == permission_type)
            .ok_or_else(|| anyhow::anyhow!("permission not found after upsert: {}", target_id))
    }

    async fn list_permission_by_target(
        &self,
        target_id: &str,
    ) -> anyhow::Result<Vec<apollo_permission::Model>> {
        Ok(apollo_permission::Entity::find()
            .filter(apollo_permission::Column::TargetId.eq(target_id))
            .all(&self.db)
            .await?)
    }

    async fn list_permission_by_type(
        &self,
        permission_type: &str,
    ) -> anyhow::Result<Vec<apollo_permission::Model>> {
        Ok(apollo_permission::Entity::find()
            .filter(apollo_permission::Column::PermissionType.eq(permission_type))
            .all(&self.db)
            .await?)
    }

    async fn get_permission_by_id(
        &self,
        id: i64,
    ) -> anyhow::Result<Option<apollo_permission::Model>> {
        Ok(apollo_permission::Entity::find_by_id(id)
            .one(&self.db)
            .await?)
    }
}

#[async_trait]
impl RolePersistence for SqlApolloPersistence {
    async fn create_role(
        &self,
        dto: crate::api::dto::RoleDTO,
    ) -> anyhow::Result<apollo_role::Model> {
        let db = &self.db;
        let now = Utc::now().naive_utc();
        let created_by = dto
            .data_change_created_by
            .clone()
            .unwrap_or_else(|| "admin".to_string());
        let active_model = apollo_role::ActiveModel {
            role_name: Set(dto.role_name),
            role_type: Set(dto.role_type),
            target_id: Set(dto.target_id),
            is_deleted: Set(false),
            deleted_at: Set(0),
            data_change_created_by: Set(created_by),
            data_change_created_time: Set(now),
            data_change_last_modified_by: Set(None),
            data_change_last_time: Set(Some(now)),
            ..Default::default()
        };
        Ok(active_model.insert(db).await?)
    }

    async fn ensure_role(
        &self,
        dto: crate::api::dto::RoleDTO,
    ) -> anyhow::Result<apollo_role::Model> {
        let db = &self.db;
        let now = Utc::now().naive_utc();
        let created_by = dto
            .data_change_created_by
            .clone()
            .unwrap_or_else(|| "admin".to_string());
        let role_name = dto.role_name.clone();
        let active_model = apollo_role::ActiveModel {
            role_name: Set(dto.role_name),
            role_type: Set(dto.role_type),
            target_id: Set(dto.target_id),
            is_deleted: Set(false),
            deleted_at: Set(0),
            data_change_created_by: Set(created_by),
            data_change_created_time: Set(now),
            data_change_last_modified_by: Set(None),
            data_change_last_time: Set(Some(now)),
            ..Default::default()
        };
        let _ = insert_if_absent(
            active_model,
            [
                apollo_role::Column::RoleName,
                apollo_role::Column::DeletedAt,
            ],
        )
        .exec_without_returning(db)
        .await?;
        self.get_role_by_name(&role_name)
            .await?
            .ok_or_else(|| anyhow::anyhow!("role not found after upsert: {}", role_name))
    }

    async fn get_role(&self, id: i64) -> anyhow::Result<Option<apollo_role::Model>> {
        Ok(apollo_role::Entity::find_by_id(id)
            .filter(apollo_role::Column::IsDeleted.eq(false))
            .one(&self.db)
            .await?)
    }

    async fn list_role_by_target(
        &self,
        target_id: &str,
    ) -> anyhow::Result<Vec<apollo_role::Model>> {
        Ok(apollo_role::Entity::find()
            .filter(apollo_role::Column::TargetId.eq(target_id))
            .filter(apollo_role::Column::IsDeleted.eq(false))
            .all(&self.db)
            .await?)
    }

    async fn get_role_by_name(
        &self,
        role_name: &str,
    ) -> anyhow::Result<Option<apollo_role::Model>> {
        Ok(apollo_role::Entity::find()
            .filter(apollo_role::Column::RoleName.eq(role_name))
            .filter(apollo_role::Column::IsDeleted.eq(false))
            .one(&self.db)
            .await?)
    }

    async fn delete_role(&self, id: i64) -> anyhow::Result<()> {
        let db = &self.db;
        let model = apollo_role::Entity::find_by_id(id)
            .filter(apollo_role::Column::IsDeleted.eq(false))
            .one(db)
            .await?
            .ok_or_else(|| anyhow::anyhow!("Role not found: {}", id))?;
        let now = Utc::now().naive_utc();
        let mut active_model: apollo_role::ActiveModel = model.into();
        active_model.is_deleted = Set(true);
        active_model.deleted_at = Set(now.and_utc().timestamp_millis());
        active_model.update(db).await?;
        Ok(())
    }

    async fn assign_role_permission(
        &self,
        role_id: i64,
        permission_id: i64,
        created_by: &str,
    ) -> anyhow::Result<()> {
        let db = &self.db;
        let now = Utc::now().naive_utc();
        let active_model = apollo_role_permission::ActiveModel {
            role_id: Set(role_id),
            permission_id: Set(permission_id),
            data_change_created_by: Set(created_by.to_string()),
            data_change_created_time: Set(now),
            data_change_last_modified_by: Set(None),
            data_change_last_time: Set(Some(now)),
            ..Default::default()
        };
        apollo_role_permission::Entity::insert(active_model)
            .exec(db)
            .await?;
        Ok(())
    }

    async fn ensure_role_permission(
        &self,
        role_id: i64,
        permission_id: i64,
        created_by: &str,
    ) -> anyhow::Result<()> {
        let db = &self.db;
        let now = Utc::now().naive_utc();
        let active_model = apollo_role_permission::ActiveModel {
            role_id: Set(role_id),
            permission_id: Set(permission_id),
            data_change_created_by: Set(created_by.to_string()),
            data_change_created_time: Set(now),
            data_change_last_modified_by: Set(None),
            data_change_last_time: Set(Some(now)),
            ..Default::default()
        };
        let _ = insert_if_absent(
            active_model,
            [
                apollo_role_permission::Column::RoleId,
                apollo_role_permission::Column::PermissionId,
                apollo_role_permission::Column::DeletedAt,
            ],
        )
        .exec_without_returning(db)
        .await?;
        Ok(())
    }

    async fn remove_role_permission(&self, role_id: i64, permission_id: i64) -> anyhow::Result<()> {
        apollo_role_permission::Entity::delete_many()
            .filter(apollo_role_permission::Column::RoleId.eq(role_id))
            .filter(apollo_role_permission::Column::PermissionId.eq(permission_id))
            .exec(&self.db)
            .await?;
        Ok(())
    }

    async fn list_role_permissions(&self, role_id: i64) -> anyhow::Result<Vec<i64>> {
        let models = apollo_role_permission::Entity::find()
            .filter(apollo_role_permission::Column::RoleId.eq(role_id))
            .all(&self.db)
            .await?;
        Ok(models.into_iter().map(|m| m.permission_id).collect())
    }

    async fn assign_role_to_user(
        &self,
        user_id: &str,
        role_id: i64,
        created_by: &str,
    ) -> anyhow::Result<()> {
        let db = &self.db;
        let now = Utc::now().naive_utc();
        let active_model = apollo_user_role::ActiveModel {
            user_id: Set(user_id.to_string()),
            role_id: Set(role_id),
            data_change_created_by: Set(created_by.to_string()),
            data_change_created_time: Set(now),
            data_change_last_modified_by: Set(None),
            data_change_last_time: Set(Some(now)),
            ..Default::default()
        };
        apollo_user_role::Entity::insert(active_model)
            .exec(db)
            .await?;
        Ok(())
    }

    async fn ensure_role_to_user(
        &self,
        user_id: &str,
        role_id: i64,
        created_by: &str,
    ) -> anyhow::Result<()> {
        let db = &self.db;
        let now = Utc::now().naive_utc();
        let active_model = apollo_user_role::ActiveModel {
            user_id: Set(user_id.to_string()),
            role_id: Set(role_id),
            data_change_created_by: Set(created_by.to_string()),
            data_change_created_time: Set(now),
            data_change_last_modified_by: Set(None),
            data_change_last_time: Set(Some(now)),
            ..Default::default()
        };
        let _ = insert_if_absent(
            active_model,
            [
                apollo_user_role::Column::UserId,
                apollo_user_role::Column::RoleId,
                apollo_user_role::Column::DeletedAt,
            ],
        )
        .exec_without_returning(db)
        .await?;
        Ok(())
    }

    async fn remove_role_from_user(&self, user_id: &str, role_id: i64) -> anyhow::Result<()> {
        apollo_user_role::Entity::delete_many()
            .filter(apollo_user_role::Column::UserId.eq(user_id))
            .filter(apollo_user_role::Column::RoleId.eq(role_id))
            .exec(&self.db)
            .await?;
        Ok(())
    }

    async fn list_role_users(&self, role_id: i64) -> anyhow::Result<Vec<String>> {
        let links = apollo_user_role::Entity::find()
            .filter(apollo_user_role::Column::RoleId.eq(role_id))
            .all(&self.db)
            .await?;
        let mut users: Vec<String> = links.into_iter().map(|l| l.user_id).collect();
        users.sort();
        users.dedup();
        Ok(users)
    }

    async fn list_user_roles(&self, user_id: &str) -> anyhow::Result<Vec<apollo_role::Model>> {
        let db = &self.db;
        let user_roles = apollo_user_role::Entity::find()
            .filter(apollo_user_role::Column::UserId.eq(user_id))
            .all(db)
            .await?;
        let role_ids: Vec<i64> = user_roles.iter().map(|ur| ur.role_id).collect();
        if role_ids.is_empty() {
            return Ok(vec![]);
        }
        Ok(apollo_role::Entity::find()
            .filter(apollo_role::Column::IsDeleted.eq(false))
            .filter(apollo_role::Column::Id.is_in(role_ids))
            .all(db)
            .await?)
    }

    async fn list_user_role_links(
        &self,
        user_id: &str,
    ) -> anyhow::Result<Vec<apollo_user_role::Model>> {
        Ok(apollo_user_role::Entity::find()
            .filter(apollo_user_role::Column::UserId.eq(user_id))
            .all(&self.db)
            .await?)
    }
}

#[async_trait]
impl UserPersistence for SqlApolloPersistence {
    async fn create_user(
        &self,
        dto: crate::api::dto::UserDTO,
    ) -> anyhow::Result<apollo_users::Model> {
        let db = &self.db;
        if apollo_users::Entity::find()
            .filter(apollo_users::Column::Username.eq(&dto.username))
            .one(db)
            .await?
            .is_some()
        {
            anyhow::bail!("User already exists: {}", dto.username);
        }
        let now = Utc::now().naive_utc();
        let created_by = dto
            .data_change_created_by
            .clone()
            .unwrap_or_else(|| dto.username.clone());
        let active_model = apollo_users::ActiveModel {
            username: Set(dto.username),
            password: Set(dto.password),
            email: Set(dto.email.unwrap_or_default()),
            enabled: Set(Some(dto.enabled)),
            user_display_name: Set(String::new()),
            data_change_created_by: Set(created_by),
            data_change_created_time: Set(now),
            data_change_last_modified_by: Set(None),
            data_change_last_time: Set(Some(now)),
            ..Default::default()
        };
        Ok(active_model.insert(db).await?)
    }

    async fn ensure_user(
        &self,
        dto: crate::api::dto::UserDTO,
    ) -> anyhow::Result<apollo_users::Model> {
        let db = &self.db;
        let username = dto.username.clone();
        let now = Utc::now().naive_utc();
        let created_by = dto
            .data_change_created_by
            .clone()
            .unwrap_or_else(|| username.clone());
        let active_model = apollo_users::ActiveModel {
            username: Set(dto.username),
            password: Set(dto.password),
            email: Set(dto.email.unwrap_or_default()),
            enabled: Set(Some(dto.enabled)),
            user_display_name: Set(String::new()),
            data_change_created_by: Set(created_by),
            data_change_created_time: Set(now),
            data_change_last_modified_by: Set(None),
            data_change_last_time: Set(Some(now)),
            ..Default::default()
        };
        let _ = insert_if_absent(active_model, [apollo_users::Column::Username])
            .exec_without_returning(db)
            .await?;
        self.get_user(&username)
            .await?
            .ok_or_else(|| anyhow::anyhow!("user not found after upsert: {}", username))
    }

    async fn get_user(&self, username: &str) -> anyhow::Result<Option<apollo_users::Model>> {
        Ok(apollo_users::Entity::find()
            .filter(apollo_users::Column::Username.eq(username))
            .one(&self.db)
            .await?)
    }

    async fn list_users(&self) -> anyhow::Result<Vec<apollo_users::Model>> {
        Ok(apollo_users::Entity::find().all(&self.db).await?)
    }

    async fn update_user(
        &self,
        username: &str,
        dto: crate::api::dto::UserDTO,
    ) -> anyhow::Result<apollo_users::Model> {
        let db = &self.db;
        let model = apollo_users::Entity::find()
            .filter(apollo_users::Column::Username.eq(username))
            .one(db)
            .await?
            .ok_or_else(|| anyhow::anyhow!("User not found: {}", username))?;

        // Upstream keeps `username` immutable: it is the account's natural key and
        // every user-role link references it.
        let mut active_model: apollo_users::ActiveModel = model.into();
        active_model.password = Set(dto.password);
        if let Some(email) = dto.email {
            active_model.email = Set(email);
        }
        active_model.enabled = Set(Some(dto.enabled));
        active_model.data_change_last_modified_by = Set(dto.data_change_created_by);
        active_model.data_change_last_time = Set(Some(Utc::now().naive_utc()));

        Ok(active_model.update(db).await?)
    }

    async fn delete_user(&self, username: &str) -> anyhow::Result<()> {
        let db = &self.db;
        let model = apollo_users::Entity::find()
            .filter(apollo_users::Column::Username.eq(username))
            .one(db)
            .await?
            .ok_or_else(|| anyhow::anyhow!("User not found: {}", username))?;

        // Dropping the role links keeps `list_user_roles` from returning roles
        // for an account that no longer exists.
        apollo_user_role::Entity::delete_many()
            .filter(apollo_user_role::Column::UserId.eq(username))
            .exec(db)
            .await?;

        apollo_users::ActiveModel::from(model).delete(db).await?;
        Ok(())
    }
}

#[async_trait]
impl ConsumerRolePersistence for SqlApolloPersistence {
    async fn assign_role_to_consumer(
        &self,
        consumer_id: i64,
        role_id: i64,
        created_by: &str,
    ) -> anyhow::Result<()> {
        let db = &self.db;
        let existing = apollo_consumer_role::Entity::find()
            .filter(apollo_consumer_role::Column::ConsumerId.eq(consumer_id))
            .filter(apollo_consumer_role::Column::RoleId.eq(role_id))
            .one(db)
            .await?;
        if existing.is_some() {
            return Ok(());
        }
        let now = Utc::now().naive_utc();
        let active_model = apollo_consumer_role::ActiveModel {
            consumer_id: Set(consumer_id),
            role_id: Set(role_id),
            data_change_created_by: Set(created_by.to_string()),
            data_change_created_time: Set(now),
            data_change_last_modified_by: Set(None),
            data_change_last_time: Set(Some(now)),
            ..Default::default()
        };
        apollo_consumer_role::Entity::insert(active_model)
            .exec(db)
            .await?;
        Ok(())
    }

    async fn remove_role_from_consumer(
        &self,
        consumer_id: i64,
        role_id: i64,
    ) -> anyhow::Result<()> {
        apollo_consumer_role::Entity::delete_many()
            .filter(apollo_consumer_role::Column::ConsumerId.eq(consumer_id))
            .filter(apollo_consumer_role::Column::RoleId.eq(role_id))
            .exec(&self.db)
            .await?;
        Ok(())
    }

    async fn list_consumer_roles(
        &self,
        consumer_id: i64,
    ) -> anyhow::Result<Vec<apollo_role::Model>> {
        let db = &self.db;
        let links = apollo_consumer_role::Entity::find()
            .filter(apollo_consumer_role::Column::ConsumerId.eq(consumer_id))
            .all(db)
            .await?;
        let role_ids: Vec<i64> = links.iter().map(|l| l.role_id).collect();
        if role_ids.is_empty() {
            return Ok(vec![]);
        }
        Ok(apollo_role::Entity::find()
            .filter(apollo_role::Column::IsDeleted.eq(false))
            .filter(apollo_role::Column::Id.is_in(role_ids))
            .all(db)
            .await?)
    }

    async fn list_consumer_role_links(&self) -> anyhow::Result<Vec<apollo_consumer_role::Model>> {
        Ok(apollo_consumer_role::Entity::find().all(&self.db).await?)
    }

    async fn create_consumer_role(
        &self,
        dto: crate::api::dto::ConsumerRoleDTO,
    ) -> anyhow::Result<apollo_consumer_role::Model> {
        let db = &self.db;
        let now = Utc::now().naive_utc();
        let created_by = dto
            .data_change_created_by
            .clone()
            .unwrap_or_else(|| "admin".to_string());
        let active_model = apollo_consumer_role::ActiveModel {
            consumer_id: Set(dto.consumer_id),
            role_id: Set(dto.role_id),
            data_change_created_by: Set(created_by),
            data_change_created_time: Set(now),
            data_change_last_modified_by: Set(None),
            data_change_last_time: Set(Some(now)),
            ..Default::default()
        };
        Ok(active_model.insert(db).await?)
    }
}

#[async_trait]
impl FavoritePersistence for SqlApolloPersistence {
    async fn create_favorite(
        &self,
        dto: crate::api::dto::FavoriteDTO,
    ) -> anyhow::Result<apollo_favorite::Model> {
        let db = &self.db;
        let existing = apollo_favorite::Entity::find()
            .filter(apollo_favorite::Column::UserId.eq(&dto.user_id))
            .filter(apollo_favorite::Column::AppId.eq(&dto.app_id))
            .one(db)
            .await?;
        if let Some(model) = existing {
            return Ok(model);
        }
        let now = Utc::now().naive_utc();
        let created_by = dto
            .data_change_created_by
            .clone()
            .unwrap_or_else(|| dto.user_id.clone());
        let active_model = apollo_favorite::ActiveModel {
            user_id: Set(dto.user_id),
            app_id: Set(dto.app_id),
            position: Set(dto.position.unwrap_or(10000)),
            data_change_created_by: Set(created_by),
            data_change_created_time: Set(now),
            data_change_last_modified_by: Set(None),
            data_change_last_time: Set(Some(now)),
            ..Default::default()
        };
        Ok(active_model.insert(db).await?)
    }

    async fn list_favorite_by_user(
        &self,
        user_id: &str,
    ) -> anyhow::Result<Vec<apollo_favorite::Model>> {
        Ok(apollo_favorite::Entity::find()
            .filter(apollo_favorite::Column::UserId.eq(user_id))
            .order_by_desc(apollo_favorite::Column::DataChangeCreatedTime)
            .all(&self.db)
            .await?)
    }

    async fn delete_favorite(&self, id: i64, user_id: &str) -> anyhow::Result<()> {
        let db = &self.db;
        let model = apollo_favorite::Entity::find_by_id(id)
            .filter(apollo_favorite::Column::UserId.eq(user_id))
            .one(db)
            .await?
            .ok_or_else(|| anyhow::anyhow!("Favorite not found: {}", id))?;
        let active_model: apollo_favorite::ActiveModel = model.into();
        active_model.delete(db).await?;
        Ok(())
    }
}

#[async_trait]
impl ServerConfigPersistence for SqlApolloPersistence {
    async fn get_server_config(
        &self,
        key: &str,
        cluster: &str,
    ) -> anyhow::Result<Option<apollo_server_config::Model>> {
        Ok(apollo_server_config::Entity::find()
            .filter(apollo_server_config::Column::Key.eq(key))
            .filter(apollo_server_config::Column::Cluster.eq(cluster))
            .filter(apollo_server_config::Column::IsDeleted.eq(false))
            .one(&self.db)
            .await?)
    }

    async fn list_server_config(&self) -> anyhow::Result<Vec<apollo_server_config::Model>> {
        Ok(apollo_server_config::Entity::find()
            .filter(apollo_server_config::Column::IsDeleted.eq(false))
            .order_by_asc(apollo_server_config::Column::Key)
            .all(&self.db)
            .await?)
    }

    async fn create_server_config(
        &self,
        dto: crate::api::dto::ServerConfigDTO,
    ) -> anyhow::Result<apollo_server_config::Model> {
        let db = &self.db;
        let existing = apollo_server_config::Entity::find()
            .filter(apollo_server_config::Column::Key.eq(&dto.key))
            .filter(apollo_server_config::Column::Cluster.eq(&dto.cluster))
            .one(db)
            .await?;
        if existing.is_some() {
            anyhow::bail!("ServerConfig already exists: {}", dto.key);
        }
        let now = Utc::now().naive_utc();
        let created_by = dto.data_change_created_by.clone().unwrap_or_default();
        let active_model = apollo_server_config::ActiveModel {
            key: Set(dto.key),
            cluster: Set(dto.cluster),
            value: Set(dto.value),
            comment: Set(dto.comment),
            data_change_created_by: Set(created_by),
            data_change_created_time: Set(now),
            ..Default::default()
        };
        Ok(active_model.insert(db).await?)
    }

    async fn update_server_config(
        &self,
        key: &str,
        cluster: &str,
        value: &str,
        operator: &str,
    ) -> anyhow::Result<()> {
        let db = &self.db;
        let model = apollo_server_config::Entity::find()
            .filter(apollo_server_config::Column::Key.eq(key))
            .filter(apollo_server_config::Column::Cluster.eq(cluster))
            .filter(apollo_server_config::Column::IsDeleted.eq(false))
            .one(db)
            .await?
            .ok_or_else(|| anyhow::anyhow!("ServerConfig not found: {}", key))?;
        let now = Utc::now().naive_utc();
        let mut active_model: apollo_server_config::ActiveModel = model.into();
        active_model.value = Set(value.to_string());
        active_model.data_change_last_modified_by = Set(Some(operator.to_string()));
        active_model.data_change_last_time = Set(Some(now));
        active_model.update(db).await?;
        Ok(())
    }

    async fn delete_server_config(
        &self,
        key: &str,
        cluster: &str,
        _operator: &str,
    ) -> anyhow::Result<()> {
        let db = &self.db;
        let model = apollo_server_config::Entity::find()
            .filter(apollo_server_config::Column::Key.eq(key))
            .filter(apollo_server_config::Column::Cluster.eq(cluster))
            .filter(apollo_server_config::Column::IsDeleted.eq(false))
            .one(db)
            .await?
            .ok_or_else(|| anyhow::anyhow!("ServerConfig not found: {}", key))?;
        let mut active_model: apollo_server_config::ActiveModel = model.into();
        active_model.is_deleted = Set(true);
        active_model.deleted_at = Set(Utc::now().timestamp_millis());
        active_model.update(db).await?;
        Ok(())
    }

    async fn create_or_update_server_config(
        &self,
        dto: crate::api::dto::ServerConfigDTO,
    ) -> anyhow::Result<apollo_server_config::Model> {
        let db = &self.db;
        let now = Utc::now().naive_utc();
        let operator = dto.data_change_created_by.clone().unwrap_or_default();
        let key = dto.key.clone();
        let cluster = dto.cluster.clone();
        let active_model = apollo_server_config::ActiveModel {
            key: Set(key.clone()),
            cluster: Set(cluster.clone()),
            value: Set(dto.value),
            comment: Set(dto.comment),
            data_change_created_by: Set(operator.clone()),
            data_change_created_time: Set(now),
            data_change_last_modified_by: Set(Some(operator)),
            data_change_last_time: Set(Some(now)),
            ..Default::default()
        };
        // The name promises create-or-update; make the write itself atomic so
        // simultaneous bootstrap nodes cannot both observe "missing" and race
        // on the unique key.
        apollo_server_config::Entity::insert(active_model)
            .on_conflict(
                OnConflict::columns([
                    apollo_server_config::Column::Key,
                    apollo_server_config::Column::Cluster,
                    apollo_server_config::Column::DeletedAt,
                ])
                .update_columns([
                    apollo_server_config::Column::Value,
                    apollo_server_config::Column::Comment,
                    apollo_server_config::Column::DataChangeLastModifiedBy,
                    apollo_server_config::Column::DataChangeLastTime,
                ])
                .to_owned(),
            )
            // MySQL returns 0 affected rows for a no-op `ON DUPLICATE KEY
            // UPDATE`, which SeaORM's `exec()` maps to `RecordNotInserted`.
            // Concurrent cluster nodes bootstrapping the same fresh schema
            // would otherwise abort startup; `exec_without_returning()`
            // returns `Ok(0)` for that no-op.
            .exec_without_returning(db)
            .await?;
        self.get_server_config(&key, &cluster)
            .await?
            .ok_or_else(|| anyhow::anyhow!("server config not found after upsert: {}", key))
    }
}

#[async_trait]
impl InstanceConfigPersistence for SqlApolloPersistence {
    async fn create_or_update_instance_config(
        &self,
        dto: crate::api::dto::InstanceConfigDTO,
    ) -> anyhow::Result<apollo_instance_config::Model> {
        let db = &self.db;
        let config_app_id = dto
            .config_app_id
            .clone()
            .unwrap_or_else(|| "default".to_string());
        let now = Utc::now().naive_utc();
        let created_by = dto
            .data_change_created_by
            .clone()
            .unwrap_or_else(|| "system".to_string());
        let release_delivery_time = dto
            .release_delivery_time
            .as_deref()
            .and_then(batata_common::datetime::parse_naive);
        let mut query = apollo_instance_config::Entity::find()
            .filter(apollo_instance_config::Column::ConfigAppId.eq(&config_app_id))
            .filter(
                apollo_instance_config::Column::ConfigNamespaceName.eq(&dto.config_namespace_name),
            );
        match dto.instance_id {
            Some(instance_id) => {
                query = query.filter(apollo_instance_config::Column::InstanceId.eq(instance_id));
            }
            None => {
                query = query.filter(apollo_instance_config::Column::InstanceId.is_null());
            }
        }
        let existing = query.one(db).await?;
        if let Some(model) = existing {
            let mut active_model: apollo_instance_config::ActiveModel = model.into();
            active_model.release_key = Set(dto.release_key);
            active_model.release_delivery_time = Set(release_delivery_time);
            active_model.data_change_last_modified_by = Set(Some(created_by));
            active_model.data_change_last_time = Set(now);
            return Ok(active_model.update(db).await?);
        }
        let active_model = apollo_instance_config::ActiveModel {
            instance_id: Set(dto.instance_id),
            config_app_id: Set(config_app_id),
            config_cluster_name: Set(dto.config_cluster_name),
            config_namespace_name: Set(dto.config_namespace_name),
            release_key: Set(dto.release_key),
            release_delivery_time: Set(release_delivery_time),
            data_change_created_by: Set(created_by),
            data_change_created_time: Set(now),
            data_change_last_modified_by: Set(None),
            data_change_last_time: Set(now),
            ..Default::default()
        };
        Ok(active_model.insert(db).await?)
    }

    async fn get_instance_config_by_instance(
        &self,
        instance_id: i64,
    ) -> anyhow::Result<Vec<apollo_instance_config::Model>> {
        Ok(apollo_instance_config::Entity::find()
            .filter(apollo_instance_config::Column::InstanceId.eq(instance_id))
            .order_by_desc(apollo_instance_config::Column::DataChangeLastTime)
            .all(&self.db)
            .await?)
    }

    async fn list_instance_config_by_app_cluster(
        &self,
        app_id: &str,
        cluster_name: &str,
        namespace_name: &str,
    ) -> anyhow::Result<Vec<apollo_instance_config::Model>> {
        Ok(apollo_instance_config::Entity::find()
            .filter(apollo_instance_config::Column::ConfigAppId.eq(app_id))
            .filter(apollo_instance_config::Column::ConfigClusterName.eq(cluster_name))
            .filter(apollo_instance_config::Column::ConfigNamespaceName.eq(namespace_name))
            .order_by_desc(apollo_instance_config::Column::DataChangeLastTime)
            .all(&self.db)
            .await?)
    }

    async fn delete_instance_config_by_instance(&self, instance_id: i64) -> anyhow::Result<()> {
        apollo_instance_config::Entity::delete_many()
            .filter(apollo_instance_config::Column::InstanceId.eq(instance_id))
            .exec(&self.db)
            .await?;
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
        let mut query = apollo_instance_config::Entity::find()
            .filter(apollo_instance_config::Column::ConfigAppId.eq(app_id))
            .filter(apollo_instance_config::Column::ConfigClusterName.eq(cluster_name))
            .filter(apollo_instance_config::Column::ConfigNamespaceName.eq(namespace_name));
        if let Some(config_app_id) = config_app_id {
            query = query.filter(apollo_instance_config::Column::ConfigAppId.eq(config_app_id));
        }
        let page = if page == 0 { 1 } else { page };
        let size = if size == 0 { 1 } else { size };
        let paginator = query
            .order_by_desc(apollo_instance_config::Column::DataChangeLastTime)
            .paginate(&self.db, size);
        let total = paginator.num_items().await?;
        let content = paginator.fetch_page(page - 1).await?;
        Ok((content, total))
    }

    async fn count_instance_config(
        &self,
        app_id: &str,
        cluster_name: &str,
        namespace_name: &str,
    ) -> anyhow::Result<u64> {
        Ok(apollo_instance_config::Entity::find()
            .filter(apollo_instance_config::Column::ConfigAppId.eq(app_id))
            .filter(apollo_instance_config::Column::ConfigClusterName.eq(cluster_name))
            .filter(apollo_instance_config::Column::ConfigNamespaceName.eq(namespace_name))
            .count(&self.db)
            .await?)
    }

    async fn list_instance_config_by_release_keys(
        &self,
        release_keys: &[String],
    ) -> anyhow::Result<Vec<apollo_instance_config::Model>> {
        Ok(apollo_instance_config::Entity::find()
            .filter(apollo_instance_config::Column::ReleaseKey.is_in(release_keys.iter().cloned()))
            .order_by_desc(apollo_instance_config::Column::DataChangeLastTime)
            .all(&self.db)
            .await?)
    }

    async fn list_instance_config_by_release_keys_not_in(
        &self,
        app_id: &str,
        cluster_name: &str,
        namespace_name: &str,
        release_keys: &[String],
    ) -> anyhow::Result<Vec<apollo_instance_config::Model>> {
        Ok(apollo_instance_config::Entity::find()
            .filter(apollo_instance_config::Column::ConfigAppId.eq(app_id))
            .filter(apollo_instance_config::Column::ConfigClusterName.eq(cluster_name))
            .filter(apollo_instance_config::Column::ConfigNamespaceName.eq(namespace_name))
            .filter(
                apollo_instance_config::Column::ReleaseKey
                    .is_in(release_keys.iter().cloned())
                    .not(),
            )
            .order_by_desc(apollo_instance_config::Column::DataChangeLastTime)
            .all(&self.db)
            .await?)
    }
}

#[async_trait]
impl ReleaseHistoryPersistence for SqlApolloPersistence {
    async fn find_release_history(
        &self,
        app_id: &str,
        cluster_name: &str,
        namespace_name: &str,
        page: u64,
        size: u64,
    ) -> anyhow::Result<(Vec<apollo_release_history::Model>, u64)> {
        let db = &self.db;
        let mut models = apollo_release_history::Entity::find()
            .filter(apollo_release_history::Column::AppId.eq(app_id))
            .filter(apollo_release_history::Column::ClusterName.eq(cluster_name))
            .filter(apollo_release_history::Column::NamespaceName.eq(namespace_name))
            .filter(apollo_release_history::Column::IsDeleted.eq(false))
            .order_by_desc(apollo_release_history::Column::DataChangeCreatedTime)
            .all(db)
            .await?;
        let total = models.len() as u64;
        let page = if page == 0 { 1 } else { page };
        let size = if size == 0 { 1 } else { size };
        let start = ((page - 1) * size) as usize;
        let page_items = if start >= models.len() {
            Vec::new()
        } else {
            models.drain(start..).take(size as usize).collect()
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
        let db = &self.db;
        let now = Utc::now().naive_utc();
        let active_model = apollo_release_history::ActiveModel {
            app_id: Set(app_id.to_string()),
            cluster_name: Set(cluster_name.to_string()),
            namespace_name: Set(namespace_name.to_string()),
            branch_name: Set(branch_name.to_string()),
            release_id: Set(release_id),
            previous_release_id: Set(previous_release_id),
            operation: Set(operation),
            operation_context: Set(operation_context.to_string()),
            is_deleted: Set(false),
            deleted_at: Set(0),
            data_change_created_by: Set(operator.to_string()),
            data_change_created_time: Set(now),
            data_change_last_modified_by: Set(Some(operator.to_string())),
            data_change_last_time: Set(Some(now)),
            ..Default::default()
        };
        Ok(active_model.insert(db).await?)
    }
}

#[async_trait]
impl ConsumerTokenPersistence for SqlApolloPersistence {
    async fn create_consumer_token(
        &self,
        consumer_id: i64,
        created_by: &str,
    ) -> anyhow::Result<apollo_consumer_token::Model> {
        let db = &self.db;
        let now = Utc::now().naive_utc();
        // Upstream ConsumerTokenService.createToken: "{consumerId}-{uuid}".
        let token = crate::auth::consumer_auth::generate_consumer_token(consumer_id);
        let active_model = apollo_consumer_token::ActiveModel {
            consumer_id: Set(consumer_id),
            token: Set(token),
            expires: Set(None),
            rate_limit: Set(0),
            data_change_created_by: Set(created_by.to_string()),
            data_change_created_time: Set(now),
            data_change_last_modified_by: Set(None),
            data_change_last_time: Set(Some(now)),
            ..Default::default()
        };
        Ok(active_model.insert(db).await?)
    }

    async fn list_tokens_by_consumer(
        &self,
        consumer_id: i64,
    ) -> anyhow::Result<Vec<apollo_consumer_token::Model>> {
        let db = &self.db;
        Ok(apollo_consumer_token::Entity::find()
            .filter(apollo_consumer_token::Column::ConsumerId.eq(consumer_id))
            .all(db)
            .await?)
    }

    async fn delete_consumer_token(&self, id: i64) -> anyhow::Result<()> {
        let db = &self.db;
        let model = apollo_consumer_token::Entity::find_by_id(id)
            .one(db)
            .await?
            .ok_or_else(|| anyhow::anyhow!("Token not found: {}", id))?;
        let active_model: apollo_consumer_token::ActiveModel = model.into();
        active_model.delete(db).await?;
        Ok(())
    }

    async fn get_consumer_token_by_token(
        &self,
        token: &str,
    ) -> anyhow::Result<Option<apollo_consumer_token::Model>> {
        let db = &self.db;
        Ok(apollo_consumer_token::Entity::find()
            .filter(apollo_consumer_token::Column::Token.eq(token))
            .one(db)
            .await?)
    }
}

#[async_trait]
impl UserTokenPersistence for SqlApolloPersistence {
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
        let db = &self.db;
        let now = Utc::now().naive_utc();
        let active_model = apollo_user_token::ActiveModel {
            user_id: Set(user_id.to_string()),
            name: Set(name.to_string()),
            token_prefix: Set(token_prefix.to_string()),
            token_hash: Set(token_hash.to_string()),
            scopes: Set(scopes.map(|s| s.to_string())),
            rate_limit: Set(rate_limit),
            expires: Set(expires.naive_utc()),
            is_deleted: Set(false),
            deleted_at: Set(0),
            data_change_created_by: Set(created_by.to_string()),
            data_change_created_time: Set(now),
            data_change_last_modified_by: Set(None),
            data_change_last_time: Set(Some(now)),
            ..Default::default()
        };
        Ok(active_model.insert(db).await?)
    }

    async fn touch_user_token(
        &self,
        id: i64,
        last_used_time: batata_common::datetime::NaiveDateTime,
        last_used_ip: Option<&str>,
        last_used_user_agent: Option<&str>,
        operator: &str,
    ) -> anyhow::Result<()> {
        let model = apollo_user_token::Entity::find_by_id(id)
            .one(&self.db)
            .await?
            .ok_or_else(|| anyhow::anyhow!("User token not found: {}", id))?;
        let mut active_model: apollo_user_token::ActiveModel = model.into();
        active_model.last_used_time = Set(Some(last_used_time));
        active_model.last_used_ip = Set(last_used_ip.map(str::to_string));
        active_model.last_used_user_agent = Set(last_used_user_agent.map(str::to_string));
        active_model.data_change_last_modified_by = Set(Some(operator.to_string()));
        active_model.data_change_last_time = Set(Some(last_used_time));
        active_model.update(&self.db).await?;
        Ok(())
    }

    async fn get_user_token_by_prefix(
        &self,
        token_prefix: &str,
    ) -> anyhow::Result<Option<apollo_user_token::Model>> {
        Ok(apollo_user_token::Entity::find()
            .filter(apollo_user_token::Column::TokenPrefix.eq(token_prefix))
            .filter(apollo_user_token::Column::IsDeleted.eq(false))
            .one(&self.db)
            .await?)
    }

    async fn list_user_tokens(
        &self,
        user_id: &str,
    ) -> anyhow::Result<Vec<apollo_user_token::Model>> {
        Ok(apollo_user_token::Entity::find()
            .filter(apollo_user_token::Column::UserId.eq(user_id))
            .filter(apollo_user_token::Column::IsDeleted.eq(false))
            .all(&self.db)
            .await?)
    }

    async fn revoke_user_token(&self, id: i64, operator: &str) -> anyhow::Result<()> {
        let db = &self.db;
        let model = apollo_user_token::Entity::find_by_id(id)
            .one(db)
            .await?
            .ok_or_else(|| anyhow::anyhow!("User token not found: {}", id))?;
        if model.revoked_at.is_none() {
            let mut active_model: apollo_user_token::ActiveModel = model.into();
            let now = Utc::now().naive_utc();
            active_model.revoked_at = Set(Some(now));
            active_model.revoked_by = Set(Some(operator.to_string()));
            active_model.data_change_last_modified_by = Set(Some(operator.to_string()));
            active_model.data_change_last_time = Set(Some(now));
            active_model.update(db).await?;
        }
        Ok(())
    }

    async fn delete_user_token(&self, id: i64) -> anyhow::Result<()> {
        let db = &self.db;
        let model = apollo_user_token::Entity::find_by_id(id)
            .one(db)
            .await?
            .ok_or_else(|| anyhow::anyhow!("User token not found: {}", id))?;
        let mut active_model: apollo_user_token::ActiveModel = model.into();
        active_model.is_deleted = Set(true);
        active_model.deleted_at = Set(Utc::now().timestamp_millis());
        active_model.update(db).await?;
        Ok(())
    }
}

#[async_trait]
impl AuthorityPersistence for SqlApolloPersistence {
    async fn list_authorities(&self, username: &str) -> anyhow::Result<Vec<String>> {
        let mut all = apollo_authorities::Entity::find()
            .filter(apollo_authorities::Column::Username.eq(username))
            .order_by_asc(apollo_authorities::Column::Authority)
            .all(&self.db)
            .await?;
        all.sort_by(|a, b| a.authority.cmp(&b.authority));
        Ok(all.into_iter().map(|m| m.authority).collect())
    }

    async fn has_authority(&self, username: &str, authority: &str) -> anyhow::Result<bool> {
        Ok(apollo_authorities::Entity::find()
            .filter(apollo_authorities::Column::Username.eq(username))
            .filter(apollo_authorities::Column::Authority.eq(authority))
            .one(&self.db)
            .await?
            .is_some())
    }

    async fn assign_authority(
        &self,
        username: &str,
        authority: &str,
    ) -> anyhow::Result<apollo_authorities::Model> {
        let db = &self.db;
        if let Some(existing) = apollo_authorities::Entity::find()
            .filter(apollo_authorities::Column::Username.eq(username))
            .filter(apollo_authorities::Column::Authority.eq(authority))
            .one(db)
            .await?
        {
            return Ok(existing);
        }
        Ok(apollo_authorities::ActiveModel {
            username: Set(username.to_string()),
            authority: Set(authority.to_string()),
            ..Default::default()
        }
        .insert(db)
        .await?)
    }

    async fn remove_authority(&self, username: &str, authority: &str) -> anyhow::Result<()> {
        apollo_authorities::Entity::delete_many()
            .filter(apollo_authorities::Column::Username.eq(username))
            .filter(apollo_authorities::Column::Authority.eq(authority))
            .exec(&self.db)
            .await?;
        Ok(())
    }
}

#[async_trait]
impl AuditLogPersistence for SqlApolloPersistence {
    async fn create_audit_log(&self, dto: NewAuditLog) -> anyhow::Result<apollo_audit_log::Model> {
        let db = &self.db;
        let now = Utc::now().naive_utc();
        let span_id = if dto.span_id.is_empty() {
            format!("span-{}", now.and_utc().timestamp_millis())
        } else {
            dto.span_id
        };
        Ok(apollo_audit_log::ActiveModel {
            trace_id: Set(dto.trace_id),
            span_id: Set(span_id),
            parent_span_id: Set(dto.parent_span_id),
            follows_from_span_id: Set(dto.follows_from_span_id),
            operator: Set(dto.operator),
            op_type: Set(dto.op_type),
            op_name: Set(dto.op_name),
            description: Set(dto.description),
            is_deleted: Set(false),
            deleted_at: Set(0),
            data_change_created_by: Set(Some(
                dto.created_by.unwrap_or_else(|| "system".to_string()),
            )),
            data_change_created_time: Set(now),
            data_change_last_modified_by: Set("system".to_string()),
            data_change_last_time: Set(now),
            ..Default::default()
        }
        .insert(db)
        .await?)
    }

    async fn create_data_influence(
        &self,
        dto: NewAuditLogDataInfluence,
    ) -> anyhow::Result<apollo_audit_log_data_influence::Model> {
        let db = &self.db;
        let now = Utc::now().naive_utc();
        Ok(apollo_audit_log_data_influence::ActiveModel {
            span_id: Set(dto.span_id),
            influence_entity_id: Set(dto.entity_id),
            influence_entity_name: Set(dto.entity_name),
            field_name: Set(dto.field_name),
            field_old_value: Set(dto.old_value),
            field_new_value: Set(dto.new_value),
            is_deleted: Set(false),
            deleted_at: Set(0),
            data_change_created_by: Set(Some(
                dto.created_by.unwrap_or_else(|| "system".to_string()),
            )),
            data_change_created_time: Set(now),
            data_change_last_modified_by: Set("system".to_string()),
            data_change_last_time: Set(now),
            ..Default::default()
        }
        .insert(db)
        .await?)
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
        let mut all = apollo_audit_log::Entity::find()
            .filter(apollo_audit_log::Column::IsDeleted.eq(false))
            // Mirrors upstream `Sort.by(DESC, "dataChangeCreatedTime", "id")`:
            // the id tie-break keeps paging stable when timestamps collide.
            .order_by_desc(apollo_audit_log::Column::DataChangeCreatedTime)
            .order_by_desc(apollo_audit_log::Column::Id)
            .all(&self.db)
            .await?;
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
        let total = all.len() as u64;
        let page = if page == 0 { 1 } else { page };
        let size = if size == 0 { 1 } else { size };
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
        Ok(apollo_audit_log_data_influence::Entity::find()
            .filter(apollo_audit_log_data_influence::Column::IsDeleted.eq(false))
            .filter(apollo_audit_log_data_influence::Column::SpanId.is_in(span_ids.to_vec()))
            .order_by_desc(apollo_audit_log_data_influence::Column::DataChangeCreatedTime)
            .all(&self.db)
            .await?)
    }
}

#[async_trait]
impl ConsumerAuditPersistence for SqlApolloPersistence {
    async fn create_consumer_audit(
        &self,
        dto: NewConsumerAudit,
    ) -> anyhow::Result<apollo_consumer_audit::Model> {
        let db = &self.db;
        let now = Utc::now().naive_utc();
        let created_by = if dto.op_by.is_empty() {
            "system".to_string()
        } else {
            dto.op_by.clone()
        };
        Ok(apollo_consumer_audit::ActiveModel {
            consumer_id: Set(Some(dto.consumer_id)),
            method: Set("POST".to_string()),
            uri: Set(String::new()),
            op_name: Set(dto.op_name),
            op_time: Set(now),
            op_by: Set(dto.op_by),
            data_change_created_by: Set(created_by),
            data_change_created_time: Set(now),
            data_change_last_modified_by: Set(None),
            data_change_last_time: Set(Some(now)),
            ..Default::default()
        }
        .insert(db)
        .await?)
    }

    async fn list_consumer_audits(
        &self,
        consumer_id: i64,
    ) -> anyhow::Result<Vec<apollo_consumer_audit::Model>> {
        Ok(apollo_consumer_audit::Entity::find()
            .filter(apollo_consumer_audit::Column::ConsumerId.eq(Some(consumer_id)))
            .order_by_desc(apollo_consumer_audit::Column::OpTime)
            .all(&self.db)
            .await?)
    }
}

#[async_trait]
impl UserTokenAuditPersistence for SqlApolloPersistence {
    async fn create_user_token_audit(
        &self,
        dto: NewUserTokenAudit,
    ) -> anyhow::Result<apollo_user_token_audit::Model> {
        let db = &self.db;
        let now = Utc::now().naive_utc();
        Ok(apollo_user_token_audit::ActiveModel {
            token_id: Set(dto.token_id),
            user_id: Set(dto.user_id),
            uri: Set(dto.uri),
            method: Set(dto.method),
            data_change_created_time: Set(now),
            data_change_last_time: Set(now),
            ..Default::default()
        }
        .insert(db)
        .await?)
    }

    async fn list_user_token_audits(
        &self,
        token_id: i64,
    ) -> anyhow::Result<Vec<apollo_user_token_audit::Model>> {
        Ok(apollo_user_token_audit::Entity::find()
            .filter(apollo_user_token_audit::Column::TokenId.eq(token_id))
            .order_by_desc(apollo_user_token_audit::Column::DataChangeCreatedTime)
            .all(&self.db)
            .await?)
    }

    async fn list_user_token_audits_by_user(
        &self,
        user_id: &str,
    ) -> anyhow::Result<Vec<apollo_user_token_audit::Model>> {
        Ok(apollo_user_token_audit::Entity::find()
            .filter(apollo_user_token_audit::Column::UserId.eq(user_id))
            .order_by_desc(apollo_user_token_audit::Column::DataChangeCreatedTime)
            .all(&self.db)
            .await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sea_orm::{DbBackend, QueryTrait};

    #[test]
    fn insert_if_absent_emits_valid_no_op_sql_on_both_backends() {
        let active_model = apollo_role_permission::ActiveModel {
            role_id: Set(1),
            permission_id: Set(2),
            ..Default::default()
        };
        let statement = insert_if_absent(
            active_model,
            [
                apollo_role_permission::Column::RoleId,
                apollo_role_permission::Column::PermissionId,
                apollo_role_permission::Column::DeletedAt,
            ],
        )
        .build(DbBackend::MySql)
        .to_string();
        assert!(
            statement.contains("ON DUPLICATE KEY UPDATE `id` = `id`"),
            "unexpected MySQL bootstrap upsert: {statement}"
        );
        assert!(
            !statement.contains("ON DUPLICATE KEY IGNORE"),
            "invalid MySQL no-op upsert: {statement}"
        );

        let active_model = apollo_role_permission::ActiveModel {
            role_id: Set(1),
            permission_id: Set(2),
            ..Default::default()
        };
        let statement = insert_if_absent(
            active_model,
            [
                apollo_role_permission::Column::RoleId,
                apollo_role_permission::Column::PermissionId,
                apollo_role_permission::Column::DeletedAt,
            ],
        )
        .build(DbBackend::Postgres)
        .to_string();
        assert!(
            statement.contains(
                "ON CONFLICT (\"role_id\", \"permission_id\", \"deleted_at\") DO NOTHING",
            ),
            "unexpected Postgres bootstrap upsert: {statement}"
        );
    }

    /// On MySQL, a no-op `ON DUPLICATE KEY UPDATE id = id` returns zero
    /// affected rows, which SeaORM's `exec()` maps to
    /// `DbErr::RecordNotInserted("None of the records are inserted")`. That
    /// kills a cluster node bootstrapping concurrently against an already
    /// seeded schema. `exec_without_returning()` returns `Ok(0)` instead, so
    /// every `insert_if_absent` bootstrap insert must use it.
    #[test]
    fn source_guard_insert_if_absent_uses_exec_without_returning() {
        let source = include_str!("portal.rs");
        // Split the literal so this test's own source does not match it.
        let marker = concat!("let _ = ", "insert_if_absent(");
        let mut count = 0;
        for (start, _) in source.match_indices(marker) {
            count += 1;
            let tail = &source[start..start + 400];
            assert!(
                tail.contains(".exec_without_returning(db)"),
                "bootstrap insert #{count} must use exec_without_returning(db)"
            );
            assert!(
                !tail.contains("\n        .exec(db)"),
                "bootstrap insert #{count} must not use exec(db)"
            );
        }
        assert_eq!(count, 5, "expected five bootstrap inserts");
    }

    /// `create_or_update_server_config` is also called during concurrent
    /// cluster bootstrap. Its MySQL `ON DUPLICATE KEY UPDATE` no-op must not
    /// surface as `DbErr::RecordNotInserted` and abort a node's startup.
    #[test]
    fn source_guard_server_config_upsert_uses_exec_without_returning() {
        let source = include_str!("portal.rs");
        let marker = "fn create_or_update_server_config";
        let start = source
            .find(marker)
            .expect("create_or_update_server_config must exist");
        let tail = &source[start..start + 2600];
        assert!(
            tail.contains(".exec_without_returning(db)"),
            "bootstrap server-config upsert must use exec_without_returning(db)"
        );
        assert!(
            !tail.contains("\n            .exec(db)"),
            "bootstrap server-config upsert must not use exec(db)"
        );
    }
}
