//! ConfigPersistence implementation for ExternalDbPersistService

use batata_common::datetime::DateTimeExt;
use batata_common::datetime::NaiveDateTimeExt;
use md5::Digest;
use std::collections::HashMap;

use async_trait::async_trait;
use batata_common::model::clamp_page;
use sea_orm::{prelude::Expr, sea_query::Asterisk, *};

use crate::entity::{config_info, config_info_gray, config_tags_relation, his_config_info};
use crate::model::*;
use crate::traits::*;

use super::ExternalDbPersistService;

/// Hard cap on the number of configs returned by `config_find_for_export`.
///
/// The export path serializes the whole result set into a single JSON body, so
/// an unbounded query could materialize an entire namespace in memory. We read
/// one extra row to detect an over-cap result and return a clear error instead
/// of silently truncating.
const MAX_EXPORT_CONFIGS: u64 = 10_000;

/// Reject an export whose row count exceeds [`MAX_EXPORT_CONFIGS`].
fn enforce_export_cap(count: usize) -> anyhow::Result<()> {
    if count as u64 > MAX_EXPORT_CONFIGS {
        anyhow::bail!(
            "config export would return more than {} configs; narrow the query (group, dataId, appName)",
            MAX_EXPORT_CONFIGS
        );
    }
    Ok(())
}

/// Escape SQL wildcard characters and convert user wildcards to SQL LIKE pattern.
#[inline]
fn escape_sql_like_pattern(input: &str) -> String {
    input
        .replace('%', "\\%")
        .replace('_', "\\_")
        .replace('*', "%")
}

/// Normalize config tags by filtering empty entries.
#[inline]
fn normalize_tags(config_tags: &str) -> Vec<&str> {
    config_tags
        .split(',')
        .map(|e| e.trim())
        .filter(|e| !e.is_empty())
        .collect()
}

/// Build ext_info JSON from tags and config entity for history records.
///
/// Uses the shared upstream-keyed builder (`c_desc` / `c_use` / `c_schema`).
fn build_ext_info(tags: &[config_tags_relation::Model], entity: &config_info::Model) -> String {
    let tag_str: String = tags
        .iter()
        .map(|t| t.tag_name.as_str())
        .collect::<Vec<_>>()
        .join(",");
    crate::model::build_formal_ext_info(
        entity.r#type.as_deref().unwrap_or_default(),
        &tag_str,
        entity.effect.as_deref().unwrap_or_default(),
        entity.src_user.as_deref().unwrap_or_default(),
        entity.c_desc.as_deref().unwrap_or_default(),
        entity.c_use.as_deref().unwrap_or_default(),
        entity.c_schema.as_deref().unwrap_or_default(),
    )
}

/// Build gray history `ext_info`, matching upstream
/// `ConfigExtInfoUtil.getExtInfoFromGrayInfo`: `gray_name`, `src_user` and a
/// stringified `gray_rule` object with `type` / `expr` / `version` / `priority`.
pub(crate) fn build_gray_ext_info(
    gray_name: &str,
    gray_rule: &str,
    src_user: &str,
) -> Option<String> {
    let mut node = serde_json::Map::new();
    if !gray_name.is_empty() {
        node.insert(
            "gray_name".to_string(),
            serde_json::Value::String(gray_name.to_string()),
        );
    }
    if !src_user.is_empty() {
        node.insert(
            "src_user".to_string(),
            serde_json::Value::String(src_user.to_string()),
        );
    }
    if !gray_rule.trim().is_empty() {
        let parsed: serde_json::Value = match serde_json::from_str(gray_rule) {
            Ok(value) => value,
            Err(_) => return None,
        };
        let mut gray_rule_node = serde_json::Map::new();
        for key in ["type", "expr", "version", "priority"] {
            if let Some(value) = parsed.get(key) {
                let text = value
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| value.to_string());
                gray_rule_node.insert(key.to_string(), serde_json::Value::String(text));
            }
        }
        node.insert(
            "gray_rule".to_string(),
            serde_json::Value::String(serde_json::Value::Object(gray_rule_node).to_string()),
        );
    }
    Some(serde_json::Value::Object(node).to_string())
}

fn config_entity_to_storage(model: config_info::Model, tags: String) -> ConfigStorageData {
    ConfigStorageData {
        id: model.id,
        data_id: model.data_id.clone(),
        group: model.group_id.clone().unwrap_or_default(),
        tenant: model.tenant_id.clone().unwrap_or_default(),
        content: model.content.clone().unwrap_or_default(),
        md5: model.md5.clone().unwrap_or_default(),
        app_name: model.app_name.clone().unwrap_or_default(),
        config_type: model.r#type.clone().unwrap_or_default(),
        desc: model.c_desc.clone().unwrap_or_default(),
        r#use: model.c_use.clone().unwrap_or_default(),
        effect: model.effect.clone().unwrap_or_default(),
        schema: model.c_schema.clone().unwrap_or_default(),
        config_tags: tags,
        encrypted_data_key: model.encrypted_data_key.clone().unwrap_or_default(),
        src_user: model.src_user.clone().unwrap_or_default(),
        src_ip: model.src_ip.clone().unwrap_or_default(),
        created_time: model
            .gmt_create
            .unwrap_or_else(batata_common::datetime::default_naive)
            .and_utc()
            .timestamp_millis(),
        modified_time: model
            .gmt_modified
            .unwrap_or_else(batata_common::datetime::default_naive)
            .and_utc()
            .timestamp_millis(),
    }
}

fn history_entity_to_storage(model: his_config_info::Model) -> ConfigHistoryStorageData {
    ConfigHistoryStorageData {
        id: model.nid,
        data_id: model.data_id,
        group: model.group_id,
        tenant: model.tenant_id.unwrap_or_default(),
        content: model.content,
        md5: model.md5.unwrap_or_default(),
        app_name: model.app_name.unwrap_or_default(),
        src_user: model.src_user.unwrap_or_default(),
        src_ip: model.src_ip.unwrap_or_default(),
        op_type: model.op_type.unwrap_or_default(),
        publish_type: model.publish_type.unwrap_or_default(),
        gray_name: model.gray_name.unwrap_or_default(),
        ext_info: model.ext_info.unwrap_or_default(),
        encrypted_data_key: model.encrypted_data_key,
        created_time: model.gmt_create.and_utc().timestamp_millis(),
        modified_time: model.gmt_modified.and_utc().timestamp_millis(),
    }
}

#[async_trait]
impl ConfigPersistence for ExternalDbPersistService {
    async fn config_find_one(
        &self,
        data_id: &str,
        group: &str,
        namespace_id: &str,
    ) -> anyhow::Result<Option<ConfigStorageData>> {
        let config_result = config_info::Entity::find()
            .filter(config_info::Column::DataId.eq(data_id))
            .filter(config_info::Column::GroupId.eq(group))
            .filter(config_info::Column::TenantId.eq(namespace_id))
            .one(&self.db)
            .await?;

        if let Some(model) = config_result {
            let tag_names = config_tags_relation::Entity::find()
                .select_only()
                .column(config_tags_relation::Column::TagName)
                .filter(config_tags_relation::Column::DataId.eq(data_id))
                .filter(config_tags_relation::Column::GroupId.eq(group))
                .filter(config_tags_relation::Column::TenantId.eq(namespace_id))
                .order_by_asc(config_tags_relation::Column::Nid)
                .into_tuple::<String>()
                .all(&self.db)
                .await?;
            let tags = tag_names.join(",");
            Ok(Some(config_entity_to_storage(model, tags)))
        } else {
            Ok(None)
        }
    }

    async fn config_search_page(
        &self,
        page_no: u64,
        page_size: u64,
        namespace_id: &str,
        data_id: &str,
        group_id: &str,
        app_name: &str,
        tags: Vec<String>,
        types: Vec<String>,
        content: &str,
        accurate: bool,
    ) -> anyhow::Result<Page<ConfigStorageData>> {
        let mut base_select =
            config_info::Entity::find().filter(config_info::Column::TenantId.eq(namespace_id));

        if !data_id.is_empty() {
            if accurate {
                base_select = base_select.filter(config_info::Column::DataId.eq(data_id));
            } else if data_id.contains('*') {
                let pattern = escape_sql_like_pattern(data_id);
                base_select = base_select.filter(config_info::Column::DataId.like(&pattern));
            } else {
                base_select = base_select.filter(config_info::Column::DataId.contains(data_id));
            }
        }
        if !group_id.is_empty() {
            if accurate {
                base_select = base_select.filter(config_info::Column::GroupId.eq(group_id));
            } else if group_id.contains('*') {
                let pattern = escape_sql_like_pattern(group_id);
                base_select = base_select.filter(config_info::Column::GroupId.like(&pattern));
            } else {
                base_select = base_select.filter(config_info::Column::GroupId.contains(group_id));
            }
        }
        if !app_name.is_empty() {
            base_select = base_select.filter(config_info::Column::AppName.eq(app_name));
        }
        if !content.is_empty() {
            if accurate {
                base_select = base_select.filter(config_info::Column::Content.eq(content));
            } else {
                base_select = base_select.filter(config_info::Column::Content.contains(content));
            }
        }
        // Upstream `findConfigInfo4Page` (accurate) ignores `types`.
        if !accurate && !types.is_empty() {
            base_select = base_select.filter(config_info::Column::Type.is_in(&types));
        }

        // Tag filtering: single subquery with GROUP BY + HAVING COUNT
        // replaces N separate subqueries (one per tag) with one query
        if !tags.is_empty() {
            let tag_count = tags.len() as i64;
            base_select = base_select.filter(
                config_info::Column::Id.in_subquery(
                    config_tags_relation::Entity::find()
                        .select_only()
                        .column(config_tags_relation::Column::Id)
                        .filter(
                            config_tags_relation::Column::TagName
                                .is_in(tags.iter().map(|t| t.as_str())),
                        )
                        .group_by(config_tags_relation::Column::Id)
                        .having(
                            Expr::col(config_tags_relation::Column::TagName)
                                .count()
                                .eq(tag_count),
                        )
                        .into_query(),
                ),
            );
        }

        // Count query
        let count_result = base_select
            .clone()
            .select_only()
            .column_as(Expr::col(Asterisk).count(), "count")
            .into_tuple::<i64>()
            .one(&self.db)
            .await?
            .unwrap_or_default() as u64;

        if count_result == 0 {
            return Ok(Page::empty());
        }

        let (offset, limit) = clamp_page(page_no, page_size);
        let items = base_select
            .offset(offset)
            .limit(limit)
            .all(&self.db)
            .await?
            .into_iter()
            .map(|m| config_entity_to_storage(m, String::new()))
            .collect();

        Ok(Page::new(count_result, page_no, limit, items))
    }

    async fn config_create_or_update_inner(
        &self,
        data_id: &str,
        group_id: &str,
        tenant_id: &str,
        content: &str,
        app_name: &str,
        src_user: &str,
        src_ip: &str,
        config_tags: &str,
        desc: &str,
        r#use: &str,
        effect: &str,
        r#type: &str,
        schema: &str,
        encrypted_data_key: &str,
        cas_md5: Option<&str>,
        change_message: Option<&str>,
    ) -> anyhow::Result<bool> {
        let md5_hash = const_hex::encode(md5::Md5::digest(content));
        let tags = normalize_tags(config_tags);
        let now = batata_common::datetime::Utc::now().naive_utc();

        // Start transaction BEFORE reading so the CAS check and UPDATE are
        // atomic — prevents TOCTOU race where two concurrent requests both
        // read the same MD5 and both pass the check. Matches Nacos's approach
        // of putting the MD5 in the UPDATE WHERE clause.
        let tx = self.db.begin().await?;

        let mut query = config_info::Entity::find()
            .filter(config_info::Column::DataId.eq(data_id))
            .filter(config_info::Column::GroupId.eq(group_id))
            .filter(config_info::Column::TenantId.eq(tenant_id));

        // CAS: add MD5 filter to the SELECT so we only get the row if MD5 matches.
        // If cas_md5 is provided but the row doesn't match, `existing` will be None
        // and we know the CAS failed (either config doesn't exist or MD5 mismatch).
        if let Some(expected_md5) = cas_md5
            && !expected_md5.is_empty()
        {
            query = query.filter(config_info::Column::Md5.eq(expected_md5));
        }

        // When CAS is active, use SELECT FOR UPDATE to lock the row
        // exclusively. This prevents the TOCTOU race: a second concurrent
        // transaction blocks here until the first commits, then re-reads
        // the updated MD5 and fails the CAS check. Without FOR UPDATE,
        // MySQL REPEATABLE READ snapshot-reads allow both to pass.
        let existing = if cas_md5.is_some() {
            query
                .lock(sea_orm::sea_query::LockType::Update)
                .one(&tx)
                .await?
        } else {
            query.one(&tx).await?
        };

        // CAS conflict check
        if cas_md5.is_some() && existing.is_none() {
            // Re-check without MD5 filter to distinguish "not exists" from "MD5 mismatch"
            let exists = config_info::Entity::find()
                .filter(config_info::Column::DataId.eq(data_id))
                .filter(config_info::Column::GroupId.eq(group_id))
                .filter(config_info::Column::TenantId.eq(tenant_id))
                .lock(sea_orm::sea_query::LockType::Update)
                .one(&tx)
                .await?;
            if exists.is_some() {
                anyhow::bail!("CAS conflict: MD5 mismatch");
            } else if cas_md5.map(|m| !m.is_empty()).unwrap_or(false) {
                anyhow::bail!("CAS conflict: config does not exist");
            }
        }

        match existing {
            Some(entity) => {
                // Update existing config
                let old_tags = config_tags_relation::Entity::find()
                    .filter(config_tags_relation::Column::Id.eq(entity.id))
                    .all(&tx)
                    .await?;

                // Record history
                let mut ext_info = build_ext_info(&old_tags, &entity);
                if let Some(message) = change_message {
                    let mut value = serde_json::from_str::<serde_json::Value>(&ext_info)
                        .unwrap_or_else(|_| serde_json::json!({}));
                    value["change_message"] = serde_json::Value::String(message.to_string());
                    ext_info = value.to_string();
                }
                let his = his_config_info::ActiveModel {
                    id: Set(entity.id),
                    nid: NotSet,
                    data_id: Set(entity.data_id.clone()),
                    group_id: Set(entity.group_id.clone().unwrap_or_default()),
                    app_name: Set(entity.app_name.clone()),
                    content: Set(entity.content.clone().unwrap_or_default()),
                    md5: Set(entity.md5.clone()),
                    gmt_create: Set(now),
                    gmt_modified: Set(now),
                    src_user: Set(Some(src_user.to_string())),
                    src_ip: Set(Some(src_ip.to_string())),
                    op_type: Set(Some("U".to_string())),
                    tenant_id: Set(Some(tenant_id.to_string())),
                    encrypted_data_key: Set(entity.encrypted_data_key.clone().unwrap_or_default()),
                    publish_type: Set(Some("formal".to_string())),
                    gray_name: Set(None),
                    ext_info: Set(Some(ext_info)),
                };
                his_config_info::Entity::insert(his).exec(&tx).await?;

                // Capture entity ID before moving into ActiveModel
                let entity_id = entity.id;

                // Update config — use set_if_not_equals to skip unchanged columns,
                // reducing the SQL UPDATE SET clause to only changed fields.
                // If nothing changed, skip the UPDATE entirely.
                let mut active: config_info::ActiveModel = entity.into();
                active.content.set_if_not_equals(Some(content.to_string()));
                active.md5.set_if_not_equals(Some(md5_hash));
                active
                    .src_user
                    .set_if_not_equals(Some(src_user.to_string()));
                active.src_ip.set_if_not_equals(Some(src_ip.to_string()));
                active
                    .app_name
                    .set_if_not_equals(Some(app_name.to_string()));
                active.c_desc.set_if_not_equals(Some(desc.to_string()));
                active.c_use.set_if_not_equals(Some(r#use.to_string()));
                active.effect.set_if_not_equals(Some(effect.to_string()));
                active.r#type.set_if_not_equals(Some(r#type.to_string()));
                active.c_schema.set_if_not_equals(Some(schema.to_string()));
                active
                    .encrypted_data_key
                    .set_if_not_equals(Some(encrypted_data_key.to_string()));
                if active.is_changed() {
                    // Only set gmt_modified when there are actual changes
                    active.gmt_modified = Set(Some(now));
                    active.update(&tx).await?;
                }

                // Update tags only if changed — skip delete+insert when tags are identical.
                // Build sorted old tag names for comparison.
                let mut old_tag_names: Vec<&str> =
                    old_tags.iter().map(|t| t.tag_name.as_str()).collect();
                old_tag_names.sort_unstable();
                let mut new_tag_names: Vec<&str> = tags.clone();
                new_tag_names.sort_unstable();

                if old_tag_names != new_tag_names {
                    if !old_tags.is_empty() {
                        config_tags_relation::Entity::delete_many()
                            .filter(config_tags_relation::Column::Id.eq(entity_id))
                            .exec(&tx)
                            .await?;
                    }
                    if !tags.is_empty() {
                        let tag_entities: Vec<config_tags_relation::ActiveModel> = tags
                            .iter()
                            .map(|tag| config_tags_relation::ActiveModel {
                                tag_name: Set((*tag).to_owned()),
                                // Upstream `addConfigTagRelationAtomic` writes
                                // `StringUtils.EMPTY`; NULL would defeat the
                                // (id, tag_name, tag_type) unique key.
                                tag_type: Set(Some(String::new())),
                                data_id: Set(data_id.to_string()),
                                group_id: Set(group_id.to_string()),
                                tenant_id: Set(Some(tenant_id.to_string())),
                                id: Set(entity_id),
                                ..Default::default()
                            })
                            .collect();
                        config_tags_relation::Entity::insert_many(tag_entities)
                            .exec(&tx)
                            .await?;
                    }
                }
            }
            None => {
                // Create new config
                let entity = config_info::ActiveModel {
                    data_id: Set(data_id.to_string()),
                    group_id: Set(Some(group_id.to_string())),
                    content: Set(Some(content.to_string())),
                    md5: Set(Some(md5_hash.clone())),
                    src_user: Set(Some(src_user.to_string())),
                    src_ip: Set(Some(src_ip.to_string())),
                    app_name: Set(Some(app_name.to_string())),
                    tenant_id: Set(Some(tenant_id.to_string())),
                    c_desc: Set(Some(desc.to_string())),
                    c_use: Set(Some(r#use.to_string())),
                    effect: Set(Some(effect.to_string())),
                    r#type: Set(Some(r#type.to_string())),
                    c_schema: Set(Some(schema.to_string())),
                    encrypted_data_key: Set(Some(encrypted_data_key.to_string())),
                    gmt_create: Set(Some(now)),
                    gmt_modified: Set(Some(now)),
                    ..Default::default()
                };

                let result = config_info::Entity::insert(entity).exec(&tx).await?;
                let new_id = result.last_insert_id;

                // Record creation in history — reuse md5_hash instead of recomputing.
                // Upstream `ConfigExtInfoUtil.getExtInfoFromConfigInfo` stores
                // `c_desc`, `c_use`, `c_schema`, `type`, `config_tags`, `effect`
                // (plus `change_message` when supplied) on the I history row.
                let tag_str = tags.join(",");
                let mut ext_info = crate::model::build_formal_ext_info(
                    r#type, &tag_str, effect, src_user, desc, r#use, schema,
                );
                if let Some(message) = change_message {
                    let mut value = serde_json::from_str::<serde_json::Value>(&ext_info)
                        .unwrap_or_else(|_| serde_json::json!({}));
                    value["change_message"] = serde_json::Value::String(message.to_string());
                    ext_info = value.to_string();
                }
                let his = his_config_info::ActiveModel {
                    id: Set(new_id),
                    nid: NotSet,
                    data_id: Set(data_id.to_string()),
                    group_id: Set(group_id.to_string()),
                    app_name: Set(Some(app_name.to_string())),
                    content: Set(content.to_string()),
                    md5: Set(Some(md5_hash)),
                    gmt_create: Set(now),
                    gmt_modified: Set(now),
                    src_user: Set(Some(src_user.to_string())),
                    src_ip: Set(Some(src_ip.to_string())),
                    op_type: Set(Some("I".to_string())),
                    tenant_id: Set(Some(tenant_id.to_string())),
                    encrypted_data_key: Set(encrypted_data_key.to_string()),
                    publish_type: Set(Some("formal".to_string())),
                    gray_name: Set(None),
                    ext_info: Set(Some(ext_info)),
                };
                his_config_info::Entity::insert(his).exec(&tx).await?;

                // Insert tags
                if !tags.is_empty() {
                    let tag_entities: Vec<config_tags_relation::ActiveModel> = tags
                        .iter()
                        .map(|tag| config_tags_relation::ActiveModel {
                            tag_name: Set((*tag).to_owned()),
                            // Upstream `addConfigTagRelationAtomic` writes
                            // `StringUtils.EMPTY`; NULL would defeat the
                            // (id, tag_name, tag_type) unique key.
                            tag_type: Set(Some(String::new())),
                            data_id: Set(data_id.to_string()),
                            group_id: Set(group_id.to_string()),
                            tenant_id: Set(Some(tenant_id.to_string())),
                            id: Set(new_id),
                            ..Default::default()
                        })
                        .collect();
                    config_tags_relation::Entity::insert_many(tag_entities)
                        .exec(&tx)
                        .await?;
                }
            }
        }

        tx.commit().await?;
        Ok(true)
    }

    async fn config_delete(
        &self,
        data_id: &str,
        group: &str,
        namespace_id: &str,
        gray_name: &str,
        client_ip: &str,
        src_user: &str,
    ) -> anyhow::Result<bool> {
        if !gray_name.is_empty() {
            return self
                .config_delete_gray(data_id, group, namespace_id, gray_name, client_ip, src_user)
                .await;
        }

        if let Some(entity) = config_info::Entity::find()
            .filter(config_info::Column::DataId.eq(data_id))
            .filter(config_info::Column::GroupId.eq(group))
            .filter(config_info::Column::TenantId.eq(namespace_id))
            .one(&self.db)
            .await?
        {
            let tags = config_tags_relation::Entity::find()
                .filter(config_tags_relation::Column::Id.eq(entity.id))
                .all(&self.db)
                .await?;

            let tx = self.db.begin().await?;

            config_info::Entity::delete_by_id(entity.id)
                .exec(&tx)
                .await?;

            if !tags.is_empty() {
                config_tags_relation::Entity::delete_many()
                    .filter(config_tags_relation::Column::Id.eq(entity.id))
                    .exec(&tx)
                    .await?;
            }

            // Record history (formal delete never carries a gray name upstream)
            let ext_info = build_ext_info(&tags, &entity);
            let now = batata_common::datetime::Utc::now().naive_utc();
            let his = his_config_info::ActiveModel {
                id: Set(entity.id),
                nid: NotSet,
                data_id: Set(entity.data_id),
                group_id: Set(entity.group_id.unwrap_or_default()),
                app_name: Set(entity.app_name),
                content: Set(entity.content.unwrap_or_default()),
                md5: Set(entity.md5),
                gmt_create: Set(now),
                gmt_modified: Set(now),
                src_user: Set(Some(src_user.to_string())),
                src_ip: Set(Some(client_ip.to_string())),
                op_type: Set(Some("D".to_string())),
                tenant_id: Set(Some(namespace_id.to_string())),
                encrypted_data_key: Set(entity.encrypted_data_key.unwrap_or_default()),
                publish_type: Set(Some("formal".to_string())),
                gray_name: Set(None),
                ext_info: Set(Some(ext_info)),
            };
            his_config_info::Entity::insert(his).exec(&tx).await?;

            tx.commit().await?;
        }

        Ok(true)
    }

    async fn config_find_gray_one(
        &self,
        data_id: &str,
        group: &str,
        namespace_id: &str,
    ) -> anyhow::Result<Option<ConfigGrayStorageData>> {
        let result = config_info_gray::Entity::find()
            .filter(config_info_gray::Column::DataId.eq(data_id))
            .filter(config_info_gray::Column::GroupId.eq(group))
            .filter(config_info_gray::Column::TenantId.eq(namespace_id))
            .one(&self.db)
            .await?;

        Ok(result.map(|m| ConfigGrayStorageData {
            id: m.id,
            data_id: m.data_id,
            group: m.group_id,
            tenant: m.tenant_id.unwrap_or_default(),
            content: m.content,
            md5: m.md5.unwrap_or_default(),
            app_name: m.app_name.unwrap_or_default(),
            gray_name: m.gray_name,
            gray_rule: m.gray_rule,
            encrypted_data_key: m.encrypted_data_key,
            src_user: m.src_user.unwrap_or_default(),
            src_ip: m.src_ip.unwrap_or_default(),
            created_time: m.gmt_create.and_utc().timestamp_millis(),
            modified_time: m.gmt_modified.and_utc().timestamp_millis(),
        }))
    }

    async fn config_find_gray_by_name(
        &self,
        data_id: &str,
        group: &str,
        namespace_id: &str,
        gray_name: &str,
    ) -> anyhow::Result<Option<ConfigGrayStorageData>> {
        let result = config_info_gray::Entity::find()
            .filter(config_info_gray::Column::DataId.eq(data_id))
            .filter(config_info_gray::Column::GroupId.eq(group))
            .filter(config_info_gray::Column::TenantId.eq(namespace_id))
            .filter(config_info_gray::Column::GrayName.eq(gray_name))
            .one(&self.db)
            .await?;

        Ok(result.map(|m| ConfigGrayStorageData {
            id: m.id,
            data_id: m.data_id,
            group: m.group_id,
            tenant: m.tenant_id.unwrap_or_default(),
            content: m.content,
            md5: m.md5.unwrap_or_default(),
            app_name: m.app_name.unwrap_or_default(),
            gray_name: m.gray_name,
            gray_rule: m.gray_rule,
            encrypted_data_key: m.encrypted_data_key,
            src_user: m.src_user.unwrap_or_default(),
            src_ip: m.src_ip.unwrap_or_default(),
            created_time: m.gmt_create.and_utc().timestamp_millis(),
            modified_time: m.gmt_modified.and_utc().timestamp_millis(),
        }))
    }

    async fn config_create_or_update_gray(
        &self,
        data_id: &str,
        group_id: &str,
        tenant_id: &str,
        content: &str,
        gray_name: &str,
        gray_rule: &str,
        src_user: &str,
        src_ip: &str,
        app_name: &str,
        encrypted_data_key: &str,
        cas_md5: Option<&str>,
    ) -> anyhow::Result<bool> {
        let md5_hash = const_hex::encode(md5::Md5::digest(content));
        let now = batata_common::datetime::Utc::now().naive_utc();
        let tx = self.db.begin().await?;

        // Upstream always keys gray rows on all four columns including grayName.
        let existing = config_info_gray::Entity::find()
            .filter(config_info_gray::Column::DataId.eq(data_id))
            .filter(config_info_gray::Column::GroupId.eq(group_id))
            .filter(config_info_gray::Column::TenantId.eq(tenant_id))
            .filter(config_info_gray::Column::GrayName.eq(gray_name))
            .lock(sea_orm::sea_query::LockType::Update)
            .one(&tx)
            .await?;

        // Upstream `insertOrUpdateGrayCas`: a missing row is inserted even
        // when casMd5 is supplied; CAS only guards updates of an existing row.
        if let (Some(expected_md5), Some(entity)) = (cas_md5, &existing) {
            let current_md5 = entity.md5.as_deref().unwrap_or("");
            // Upstream `updateConfigInfo4GrayCas` SQL:
            // `WHERE ... AND (md5 = ? OR md5 IS NULL OR md5 = '')`.
            // Empty/null stored md5 bypasses the comparison.
            if !current_md5.is_empty() && current_md5 != expected_md5 {
                anyhow::bail!(
                    "CAS conflict: expected md5={}, actual md5={}",
                    expected_md5,
                    current_md5
                );
            }
        }

        match existing {
            Some(entity) => {
                // History records the OLD gray version (upstream updateConfigInfo4Gray).
                let old_rule = entity.gray_rule.clone();
                let old_src_user = entity.src_user.clone().unwrap_or_default();
                let ext_info = build_gray_ext_info(gray_name, &old_rule, &old_src_user);
                let his = his_config_info::ActiveModel {
                    id: Set(entity.id),
                    nid: NotSet,
                    data_id: Set(entity.data_id.clone()),
                    group_id: Set(entity.group_id.clone()),
                    app_name: Set(entity.app_name.clone()),
                    content: Set(entity.content.clone()),
                    md5: Set(entity.md5.clone()),
                    gmt_create: Set(now),
                    gmt_modified: Set(now),
                    src_user: Set(Some(src_user.to_string())),
                    src_ip: Set(Some(src_ip.to_string())),
                    op_type: Set(Some("U".to_string())),
                    tenant_id: Set(entity.tenant_id.clone()),
                    encrypted_data_key: Set(entity.encrypted_data_key.clone()),
                    publish_type: Set(Some("gray".to_string())),
                    gray_name: Set(Some(gray_name.to_string())),
                    ext_info: Set(ext_info),
                };
                his_config_info::Entity::insert(his).exec(&tx).await?;

                let mut active: config_info_gray::ActiveModel = entity.into();
                active.content = Set(content.to_string());
                active.md5 = Set(Some(md5_hash));
                active.gray_rule = Set(gray_rule.to_string());
                active.src_user = Set(Some(src_user.to_string()));
                active.src_ip = Set(Some(src_ip.to_string()));
                active.app_name = Set(Some(app_name.to_string()));
                active.encrypted_data_key = Set(encrypted_data_key.to_string());
                active.gmt_modified = Set(now);
                active.update(&tx).await?;
            }
            None => {
                // History records the NEW gray version (upstream addConfigInfo4Gray).
                let ext_info = build_gray_ext_info(gray_name, gray_rule, src_user);
                let his = his_config_info::ActiveModel {
                    id: Set(0),
                    nid: NotSet,
                    data_id: Set(data_id.to_string()),
                    group_id: Set(group_id.to_string()),
                    app_name: Set(Some(app_name.to_string())),
                    content: Set(content.to_string()),
                    md5: Set(Some(md5_hash.clone())),
                    gmt_create: Set(now),
                    gmt_modified: Set(now),
                    src_user: Set(Some(src_user.to_string())),
                    src_ip: Set(Some(src_ip.to_string())),
                    op_type: Set(Some("I".to_string())),
                    tenant_id: Set(Some(tenant_id.to_string())),
                    encrypted_data_key: Set(encrypted_data_key.to_string()),
                    publish_type: Set(Some("gray".to_string())),
                    gray_name: Set(Some(gray_name.to_string())),
                    ext_info: Set(ext_info),
                };
                his_config_info::Entity::insert(his).exec(&tx).await?;

                let entity = config_info_gray::ActiveModel {
                    data_id: Set(data_id.to_string()),
                    group_id: Set(group_id.to_string()),
                    content: Set(content.to_string()),
                    md5: Set(Some(md5_hash)),
                    src_user: Set(Some(src_user.to_string())),
                    src_ip: Set(Some(src_ip.to_string())),
                    gmt_create: Set(now),
                    gmt_modified: Set(now),
                    app_name: Set(Some(app_name.to_string())),
                    tenant_id: Set(Some(tenant_id.to_string())),
                    gray_name: Set(gray_name.to_string()),
                    gray_rule: Set(gray_rule.to_string()),
                    encrypted_data_key: Set(encrypted_data_key.to_string()),
                    ..Default::default()
                };
                config_info_gray::Entity::insert(entity).exec(&tx).await?;
            }
        }

        tx.commit().await?;
        Ok(true)
    }

    async fn config_find_all_grays(
        &self,
        data_id: &str,
        group: &str,
        namespace_id: &str,
    ) -> anyhow::Result<Vec<ConfigGrayStorageData>> {
        let results = config_info_gray::Entity::find()
            .filter(config_info_gray::Column::DataId.eq(data_id))
            .filter(config_info_gray::Column::GroupId.eq(group))
            .filter(config_info_gray::Column::TenantId.eq(namespace_id))
            .all(&self.db)
            .await?;

        Ok(results
            .into_iter()
            .map(|m| ConfigGrayStorageData {
                id: m.id,
                data_id: m.data_id,
                group: m.group_id,
                tenant: m.tenant_id.unwrap_or_default(),
                content: m.content,
                md5: m.md5.unwrap_or_default(),
                app_name: m.app_name.unwrap_or_default(),
                gray_name: m.gray_name,
                gray_rule: m.gray_rule,
                encrypted_data_key: m.encrypted_data_key,
                src_user: m.src_user.unwrap_or_default(),
                src_ip: m.src_ip.unwrap_or_default(),
                created_time: m.gmt_create.and_utc().timestamp_millis(),
                modified_time: m.gmt_modified.and_utc().timestamp_millis(),
            })
            .collect())
    }

    async fn config_delete_gray(
        &self,
        data_id: &str,
        group: &str,
        namespace_id: &str,
        gray_name: &str,
        client_ip: &str,
        src_user: &str,
    ) -> anyhow::Result<bool> {
        let tx = self.db.begin().await?;
        let mut finder = config_info_gray::Entity::find()
            .filter(config_info_gray::Column::DataId.eq(data_id))
            .filter(config_info_gray::Column::GroupId.eq(group))
            .filter(config_info_gray::Column::TenantId.eq(namespace_id));
        if !gray_name.is_empty() {
            finder = finder.filter(config_info_gray::Column::GrayName.eq(gray_name));
        }
        let existing = finder.all(&tx).await?;
        if existing.is_empty() {
            tx.commit().await?;
            return Ok(false);
        }

        let now = batata_common::datetime::Utc::now().naive_utc();
        for entity in &existing {
            // Upstream removeConfigInfoGray records one D row per removed gray
            // version with its OLD content/md5 and publish_type=gray.
            let ext_info = build_gray_ext_info(
                &entity.gray_name,
                &entity.gray_rule,
                &entity.src_user.clone().unwrap_or_default(),
            );
            let his = his_config_info::ActiveModel {
                id: Set(entity.id),
                nid: NotSet,
                data_id: Set(entity.data_id.clone()),
                group_id: Set(entity.group_id.clone()),
                app_name: Set(entity.app_name.clone()),
                content: Set(entity.content.clone()),
                md5: Set(entity.md5.clone()),
                gmt_create: Set(now),
                gmt_modified: Set(now),
                src_user: Set(Some(src_user.to_string())),
                src_ip: Set(Some(client_ip.to_string())),
                op_type: Set(Some("D".to_string())),
                tenant_id: Set(entity.tenant_id.clone()),
                encrypted_data_key: Set(entity.encrypted_data_key.clone()),
                publish_type: Set(Some("gray".to_string())),
                gray_name: Set(Some(entity.gray_name.clone())),
                ext_info: Set(ext_info),
            };
            his_config_info::Entity::insert(his).exec(&tx).await?;

            config_info_gray::Entity::delete_many()
                .filter(config_info_gray::Column::DataId.eq(&entity.data_id))
                .filter(config_info_gray::Column::GroupId.eq(&entity.group_id))
                .filter(config_info_gray::Column::TenantId.eq(entity.tenant_id.clone()))
                .filter(config_info_gray::Column::GrayName.eq(&entity.gray_name))
                .exec(&tx)
                .await?;
        }
        tx.commit().await?;
        Ok(true)
    }

    async fn config_batch_delete(
        &self,
        ids: &[i64],
        client_ip: &str,
        src_user: &str,
    ) -> anyhow::Result<usize> {
        if ids.is_empty() {
            return Ok(0);
        }

        let tx = self.db.begin().await?;
        let now = batata_common::datetime::Utc::now().naive_utc();

        // Bulk fetch all entities in a single query instead of N individual queries
        let entities: Vec<config_info::Model> = config_info::Entity::find()
            .filter(config_info::Column::Id.is_in(ids.iter().copied()))
            .all(&tx)
            .await?;

        if entities.is_empty() {
            tx.commit().await?;
            return Ok(0);
        }

        // Bulk insert history records
        let history_records: Vec<his_config_info::ActiveModel> = entities
            .iter()
            .map(|entity| his_config_info::ActiveModel {
                id: Set(entity.id),
                nid: NotSet,
                data_id: Set(entity.data_id.clone()),
                group_id: Set(entity.group_id.clone().unwrap_or_default()),
                app_name: Set(entity.app_name.clone()),
                content: Set(entity.content.clone().unwrap_or_default()),
                md5: Set(entity.md5.clone()),
                gmt_create: Set(now),
                gmt_modified: Set(now),
                src_user: Set(Some(src_user.to_string())),
                src_ip: Set(Some(client_ip.to_string())),
                op_type: Set(Some("D".to_string())),
                tenant_id: Set(entity.tenant_id.clone()),
                encrypted_data_key: Set(entity.encrypted_data_key.clone().unwrap_or_default()),
                publish_type: Set(Some("formal".to_string())),
                gray_name: Set(None),
                ext_info: Set(None),
            })
            .collect();

        let deleted = entities.len();
        his_config_info::Entity::insert_many(history_records)
            .exec(&tx)
            .await?;

        // Bulk delete all configs in a single query
        let found_ids: Vec<i64> = entities.iter().map(|e| e.id).collect();
        config_info::Entity::delete_many()
            .filter(config_info::Column::Id.is_in(found_ids))
            .exec(&tx)
            .await?;

        tx.commit().await?;
        Ok(deleted)
    }

    async fn config_history_find_by_id(
        &self,
        nid: i64,
    ) -> anyhow::Result<Option<ConfigHistoryStorageData>> {
        let result = his_config_info::Entity::find()
            .filter(his_config_info::Column::Nid.eq(nid))
            .one(&self.db)
            .await?;

        Ok(result.map(history_entity_to_storage))
    }

    async fn config_history_search_page(
        &self,
        data_id: &str,
        group: &str,
        namespace_id: &str,
        page_no: u64,
        page_size: u64,
    ) -> anyhow::Result<Page<ConfigHistoryStorageData>> {
        let mut select = his_config_info::Entity::find()
            .filter(his_config_info::Column::TenantId.eq(namespace_id));

        if !data_id.is_empty() {
            select = select.filter(his_config_info::Column::DataId.contains(data_id));
        }
        if !group.is_empty() {
            select = select.filter(his_config_info::Column::GroupId.contains(group));
        }

        let count = select
            .clone()
            .select_only()
            .column_as(Expr::col(Asterisk).count(), "count")
            .into_tuple::<i64>()
            .one(&self.db)
            .await?
            .unwrap_or_default() as u64;

        if count == 0 {
            return Ok(Page::empty());
        }

        let (offset, limit) = clamp_page(page_no, page_size);
        let items = select
            .order_by_desc(his_config_info::Column::Nid)
            .offset(offset)
            .limit(limit)
            .all(&self.db)
            .await?
            .into_iter()
            .map(history_entity_to_storage)
            .collect();

        Ok(Page::new(count, page_no, limit, items))
    }

    async fn config_count_by_namespace(&self, namespace_id: &str) -> anyhow::Result<i64> {
        let count = config_info::Entity::find()
            .select_only()
            .column_as(Expr::col(Asterisk).count(), "count")
            .filter(config_info::Column::TenantId.eq(namespace_id))
            .into_tuple::<i64>()
            .one(&self.db)
            .await?
            .unwrap_or_default();

        Ok(count)
    }

    async fn config_find_all_group_names(&self, namespace_id: &str) -> anyhow::Result<Vec<String>> {
        let groups = config_info::Entity::find()
            .select_only()
            .column(config_info::Column::GroupId)
            .filter(config_info::Column::TenantId.eq(namespace_id))
            .group_by(config_info::Column::GroupId)
            .into_tuple::<Option<String>>()
            .all(&self.db)
            .await?
            .into_iter()
            .flatten()
            .collect();

        Ok(groups)
    }

    async fn config_history_get_previous(
        &self,
        data_id: &str,
        group: &str,
        namespace_id: &str,
        current_nid: i64,
    ) -> anyhow::Result<Option<ConfigHistoryStorageData>> {
        let result = his_config_info::Entity::find()
            .filter(his_config_info::Column::TenantId.eq(namespace_id))
            .filter(his_config_info::Column::DataId.eq(data_id))
            .filter(his_config_info::Column::GroupId.eq(group))
            .filter(his_config_info::Column::Nid.lt(current_nid))
            .order_by_desc(his_config_info::Column::Nid)
            .one(&self.db)
            .await?;

        Ok(result.map(history_entity_to_storage))
    }

    async fn config_history_search_with_filters(
        &self,
        data_id: &str,
        group: &str,
        namespace_id: &str,
        op_type: Option<&str>,
        src_user: Option<&str>,
        start_time: Option<i64>,
        end_time: Option<i64>,
        page_no: u64,
        page_size: u64,
    ) -> anyhow::Result<Page<ConfigHistoryStorageData>> {
        let mut select = his_config_info::Entity::find();
        if !namespace_id.is_empty() {
            select = select.filter(his_config_info::Column::TenantId.eq(namespace_id));
        }

        if !data_id.is_empty() {
            select = select.filter(his_config_info::Column::DataId.contains(data_id));
        }
        if !group.is_empty() {
            select = select.filter(his_config_info::Column::GroupId.contains(group));
        }
        if let Some(op) = op_type {
            select = select.filter(his_config_info::Column::OpType.eq(op));
        }
        if let Some(user) = src_user {
            select = select.filter(his_config_info::Column::SrcUser.contains(user));
        }
        if let Some(start) = start_time
            && let Some(dt) = batata_common::datetime::from_millis(start)
        {
            select = select.filter(his_config_info::Column::GmtModified.gte(dt.naive_utc()));
        }
        if let Some(end) = end_time
            && let Some(dt) = batata_common::datetime::from_millis(end)
        {
            // Include records up to the end of the second (whole-second boundaries
            // would otherwise exclude sub-second records created at the boundary).
            select = select.filter(
                his_config_info::Column::GmtModified
                    .lte(dt.naive_utc() + batata_common::datetime::Duration::seconds(1)),
            );
        }

        let count = select
            .clone()
            .select_only()
            .column_as(Expr::col(Asterisk).count(), "count")
            .into_tuple::<i64>()
            .one(&self.db)
            .await?
            .unwrap_or_default() as u64;

        if count == 0 {
            return Ok(Page::empty());
        }

        let (offset, limit) = clamp_page(page_no, page_size);
        let items = select
            .order_by_desc(his_config_info::Column::Nid)
            .offset(offset)
            .limit(limit)
            .all(&self.db)
            .await?
            .into_iter()
            .map(history_entity_to_storage)
            .collect();

        Ok(Page::new(count, page_no, limit, items))
    }

    async fn config_find_by_namespace(
        &self,
        namespace_id: &str,
    ) -> anyhow::Result<Vec<ConfigStorageData>> {
        let configs = config_info::Entity::find()
            .filter(config_info::Column::TenantId.eq(namespace_id))
            .all(&self.db)
            .await?;

        // Batch fetch tags for all configs (avoids N+1 queries)
        let config_ids: Vec<i64> = configs.iter().map(|c| c.id).collect();

        let tags = if !config_ids.is_empty() {
            config_tags_relation::Entity::find()
                .filter(config_tags_relation::Column::Id.is_in(config_ids))
                .order_by_asc(config_tags_relation::Column::Id)
                .order_by_asc(config_tags_relation::Column::Nid)
                .all(&self.db)
                .await?
        } else {
            vec![]
        };

        // Group tags by config id
        let mut tags_map: HashMap<i64, Vec<String>> = HashMap::with_capacity(configs.len());
        for tag in tags {
            tags_map.entry(tag.id).or_default().push(tag.tag_name);
        }

        // Convert to ConfigStorageData with tags
        let result: Vec<ConfigStorageData> = configs
            .into_iter()
            .map(|c| {
                let config_tags = tags_map.get(&c.id).map(|t| t.join(",")).unwrap_or_default();
                config_entity_to_storage(c, config_tags)
            })
            .collect();

        Ok(result)
    }

    async fn config_find_for_export(
        &self,
        namespace_id: &str,
        group: Option<&str>,
        data_ids: Option<Vec<String>>,
        app_name: Option<&str>,
    ) -> anyhow::Result<Vec<ConfigStorageData>> {
        let mut query = config_info::Entity::find()
            .filter(config_info::Column::TenantId.eq(namespace_id))
            .order_by_asc(config_info::Column::GroupId)
            .order_by_asc(config_info::Column::DataId);

        if let Some(g) = group
            && !g.is_empty()
        {
            query = query.filter(config_info::Column::GroupId.eq(g));
        }

        if let Some(ref ids) = data_ids
            && !ids.is_empty()
        {
            query = query.filter(config_info::Column::DataId.is_in(ids.clone()));
        }

        if let Some(app) = app_name
            && !app.is_empty()
        {
            query = query.filter(config_info::Column::AppName.eq(app));
        }

        // Read at most MAX+1 rows so an over-cap result is detected instead of
        // silently truncated, and cap the DB work up front.
        let configs = query.limit(MAX_EXPORT_CONFIGS + 1).all(&self.db).await?;
        enforce_export_cap(configs.len())?;

        // Fetch tags for all matching configs
        let config_ids: Vec<i64> = configs.iter().map(|c| c.id).collect();

        let tags = if !config_ids.is_empty() {
            config_tags_relation::Entity::find()
                .filter(config_tags_relation::Column::Id.is_in(config_ids))
                .order_by_asc(config_tags_relation::Column::Id)
                .order_by_asc(config_tags_relation::Column::Nid)
                .all(&self.db)
                .await?
        } else {
            vec![]
        };

        // Group tags by config id
        let mut tags_map: HashMap<i64, Vec<String>> = HashMap::with_capacity(configs.len());
        for tag in tags {
            tags_map.entry(tag.id).or_default().push(tag.tag_name);
        }

        // Convert to ConfigStorageData with tags
        let result: Vec<ConfigStorageData> = configs
            .into_iter()
            .map(|c| {
                let config_tags = tags_map.get(&c.id).map(|t| t.join(",")).unwrap_or_default();
                config_entity_to_storage(c, config_tags)
            })
            .collect();

        Ok(result)
    }

    async fn config_find_by_ids(&self, ids: &[i64]) -> anyhow::Result<Vec<ConfigStorageData>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let models = config_info::Entity::find()
            .filter(config_info::Column::Id.is_in(ids.iter().copied()))
            .all(&self.db)
            .await?;

        // Batch fetch tags for all configs (avoids N+1 queries)
        let config_ids: Vec<i64> = models.iter().map(|c| c.id).collect();

        let tags = if !config_ids.is_empty() {
            config_tags_relation::Entity::find()
                .filter(config_tags_relation::Column::Id.is_in(config_ids))
                .order_by_asc(config_tags_relation::Column::Id)
                .order_by_asc(config_tags_relation::Column::Nid)
                .all(&self.db)
                .await?
        } else {
            vec![]
        };

        // Group tags by config id
        let mut tags_map: HashMap<i64, Vec<String>> = HashMap::with_capacity(models.len());
        for tag in tags {
            tags_map.entry(tag.id).or_default().push(tag.tag_name);
        }

        // Convert to ConfigStorageData with tags
        let result: Vec<ConfigStorageData> = models
            .into_iter()
            .map(|c| {
                let config_tags = tags_map.get(&c.id).map(|t| t.join(",")).unwrap_or_default();
                config_entity_to_storage(c, config_tags)
            })
            .collect();

        Ok(result)
    }

    async fn config_update_metadata(
        &self,
        data_id: &str,
        group: &str,
        namespace_id: &str,
        config_tags: Option<&str>,
        desc: Option<&str>,
    ) -> anyhow::Result<bool> {
        // Upstream `ExternalConfigInfoPersistServiceImpl.updateConfigInfoMetadata`
        // resolves the config first: a missing config is a NOT_FOUND, and every
        // tag row carries the owning config's `id` (the column is NOT NULL with
        // no default, so it can never be left unset).
        let config = config_info::Entity::find()
            .filter(config_info::Column::DataId.eq(data_id))
            .filter(config_info::Column::GroupId.eq(group))
            .filter(config_info::Column::TenantId.eq(namespace_id))
            .one(&self.db)
            .await?;
        let Some(config) = config else {
            return Err(anyhow::anyhow!(
                "config is not found for dataId={}, group={}",
                data_id,
                group
            ));
        };
        let config_id = config.id;

        // Update the config_info record only when `desc` was supplied, and
        // refresh `gmt_modified` like upstream `gmt_modified@NOW()`.
        let mut rows_affected = 0;
        if let Some(desc) = desc {
            let result = config_info::Entity::update_many()
                .filter(config_info::Column::Id.eq(config_id))
                .col_expr(config_info::Column::CDesc, Expr::value(desc))
                .col_expr(
                    config_info::Column::GmtModified,
                    Expr::value(batata_common::datetime::Utc::now().naive_utc()),
                )
                .exec(&self.db)
                .await?;
            rows_affected = result.rows_affected;
        }

        // Update tags only when `config_tags` was supplied (upstream
        // `removeTagByIdAtomic` + `addConfigTagsRelation`).
        if let Some(config_tags) = config_tags {
            config_tags_relation::Entity::delete_many()
                .filter(config_tags_relation::Column::Id.eq(config_id))
                .exec(&self.db)
                .await?;

            if !config_tags.is_empty() {
                let tags = normalize_tags(config_tags);
                let tag_entities: Vec<config_tags_relation::ActiveModel> = tags
                    .iter()
                    .map(|tag| config_tags_relation::ActiveModel {
                        id: Set(config_id),
                        tag_name: Set((*tag).to_string()),
                        // Upstream passes `StringUtils.EMPTY`, not NULL: the unique
                        // key is (id, tag_name, tag_type) and NULLs are always
                        // distinct, which would silently duplicate tag rows.
                        tag_type: Set(Some(String::new())),
                        data_id: Set(data_id.to_string()),
                        group_id: Set(group.to_string()),
                        tenant_id: Set(Some(namespace_id.to_string())),
                        ..Default::default()
                    })
                    .collect();
                if !tag_entities.is_empty() {
                    config_tags_relation::Entity::insert_many(tag_entities)
                        .exec(&self.db)
                        .await?;
                }
            }
        }

        Ok(rows_affected > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforce_export_cap_allows_within_limit() {
        // Success path: empty and exactly-at-cap results are accepted.
        assert!(enforce_export_cap(0).is_ok());
        assert!(enforce_export_cap(MAX_EXPORT_CONFIGS as usize).is_ok());
    }

    #[test]
    fn enforce_export_cap_rejects_over_limit() {
        // Guard: an over-cap result must be rejected with a clear error rather
        // than silently truncated. Removing the check makes this assertion fail.
        let err = enforce_export_cap(MAX_EXPORT_CONFIGS as usize + 1).unwrap_err();
        assert!(err.to_string().contains("narrow the query"));
    }
}
