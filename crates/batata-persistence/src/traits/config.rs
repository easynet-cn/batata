//! Config persistence trait
//!
//! Defines the interface for configuration storage operations.

use std::collections::HashMap;

use async_trait::async_trait;

use crate::model::{ConfigGrayStorageData, ConfigHistoryStorageData, ConfigStorageData, Page};

/// Configuration persistence operations
#[async_trait]
pub trait ConfigPersistence: Send + Sync {
    /// Find a single config by data_id, group, and namespace_id
    async fn config_find_one(
        &self,
        data_id: &str,
        group: &str,
        namespace_id: &str,
    ) -> anyhow::Result<Option<ConfigStorageData>>;

    /// Search configs with pagination and filters
    #[allow(clippy::too_many_arguments)]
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
    ) -> anyhow::Result<Page<ConfigStorageData>>;

    /// Create or update a config, including an optional publish operation
    /// message stored in the history record's `ext_info` (Nacos 3.3.1 #10978).
    /// If `cas_md5` is Some, performs Compare-And-Swap.
    #[allow(clippy::too_many_arguments)]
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
    ) -> anyhow::Result<bool>;

    /// Create or update a config without an operation message.
    #[allow(clippy::too_many_arguments)]
    async fn config_create_or_update(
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
    ) -> anyhow::Result<bool> {
        self.config_create_or_update_inner(
            data_id,
            group_id,
            tenant_id,
            content,
            app_name,
            src_user,
            src_ip,
            config_tags,
            desc,
            r#use,
            effect,
            r#type,
            schema,
            encrypted_data_key,
            cas_md5,
            None,
        )
        .await
    }

    /// Create or update a config with an optional publish operation message.
    #[allow(clippy::too_many_arguments)]
    async fn config_create_or_update_with_change_message(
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
        self.config_create_or_update_inner(
            data_id,
            group_id,
            tenant_id,
            content,
            app_name,
            src_user,
            src_ip,
            config_tags,
            desc,
            r#use,
            effect,
            r#type,
            schema,
            encrypted_data_key,
            cas_md5,
            change_message,
        )
        .await
    }

    /// Delete a config
    #[allow(clippy::too_many_arguments)]
    async fn config_delete(
        &self,
        data_id: &str,
        group: &str,
        namespace_id: &str,
        gray_name: &str,
        client_ip: &str,
        src_user: &str,
    ) -> anyhow::Result<bool>;

    /// Find gray/beta config (first row; prefer `config_find_gray_by_name`
    /// when an exact gray version is required).
    async fn config_find_gray_one(
        &self,
        data_id: &str,
        group: &str,
        namespace_id: &str,
    ) -> anyhow::Result<Option<ConfigGrayStorageData>>;

    /// Find an exact gray version by name.
    ///
    /// Upstream `findConfigInfo4Gray` always keys on
    /// `(dataId, group, tenantId, grayName)`. Implementations may override
    /// this for an index lookup; the default filters `config_find_all_grays`.
    async fn config_find_gray_by_name(
        &self,
        data_id: &str,
        group: &str,
        namespace_id: &str,
        gray_name: &str,
    ) -> anyhow::Result<Option<ConfigGrayStorageData>> {
        let grays = self
            .config_find_all_grays(data_id, group, namespace_id)
            .await?;
        Ok(grays.into_iter().find(|g| g.gray_name == gray_name))
    }

    /// Create or update gray/beta config.
    /// If `cas_md5` is Some, performs Compare-And-Swap: only updates if current gray MD5 matches.
    #[allow(clippy::too_many_arguments)]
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
    ) -> anyhow::Result<bool>;

    /// Find all gray configs for a given data_id/group/namespace
    async fn config_find_all_grays(
        &self,
        data_id: &str,
        group: &str,
        namespace_id: &str,
    ) -> anyhow::Result<Vec<ConfigGrayStorageData>>;

    /// Delete gray/beta config (optionally filtered by gray_name)
    async fn config_delete_gray(
        &self,
        data_id: &str,
        group: &str,
        namespace_id: &str,
        gray_name: &str,
        client_ip: &str,
        src_user: &str,
    ) -> anyhow::Result<bool>;

    /// Batch delete configs by IDs
    async fn config_batch_delete(
        &self,
        ids: &[i64],
        client_ip: &str,
        src_user: &str,
    ) -> anyhow::Result<usize>;

    /// Find a config history entry by its ID (nid)
    async fn config_history_find_by_id(
        &self,
        nid: i64,
    ) -> anyhow::Result<Option<ConfigHistoryStorageData>>;

    /// Search config history with pagination
    async fn config_history_search_page(
        &self,
        data_id: &str,
        group: &str,
        namespace_id: &str,
        page_no: u64,
        page_size: u64,
    ) -> anyhow::Result<Page<ConfigHistoryStorageData>>;

    /// Count configs in a namespace
    async fn config_count_by_namespace(&self, namespace_id: &str) -> anyhow::Result<i64>;

    /// Find all group names in a namespace
    async fn config_find_all_group_names(&self, namespace_id: &str) -> anyhow::Result<Vec<String>>;

    /// Get the previous version of a config history entry
    async fn config_history_get_previous(
        &self,
        data_id: &str,
        group: &str,
        namespace_id: &str,
        current_nid: i64,
    ) -> anyhow::Result<Option<ConfigHistoryStorageData>>;

    /// Find all configs in a namespace (lightweight, without content)
    async fn config_find_by_namespace(
        &self,
        namespace_id: &str,
    ) -> anyhow::Result<Vec<ConfigStorageData>>;

    /// Search config history with advanced filters (op_type, src_user, time range)
    #[allow(clippy::too_many_arguments)]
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
    ) -> anyhow::Result<Page<ConfigHistoryStorageData>>;

    /// Find configs for export with optional filters
    async fn config_find_for_export(
        &self,
        namespace_id: &str,
        group: Option<&str>,
        data_ids: Option<Vec<String>>,
        app_name: Option<&str>,
    ) -> anyhow::Result<Vec<ConfigStorageData>>;

    /// Find configs by their database IDs (for clone operations)
    async fn config_find_by_ids(&self, ids: &[i64]) -> anyhow::Result<Vec<ConfigStorageData>>;

    /// Update only config metadata (tags and description) without changing content.
    /// `None` means the field was omitted and must be left unchanged (upstream
    /// `ConfigFormV3` null semantics); `Some("")` clears it.
    async fn config_update_metadata(
        &self,
        data_id: &str,
        group: &str,
        namespace_id: &str,
        config_tags: Option<&str>,
        desc: Option<&str>,
    ) -> anyhow::Result<bool>;

    /// Batch find config MD5 hashes for multiple (data_id, group, namespace_id) tuples.
    /// Returns a map of group_key (data_id+group+namespace_id) -> md5.
    /// Default implementation falls back to N individual config_find_one calls.
    async fn config_find_md5_batch(
        &self,
        keys: &[(String, String, String)],
    ) -> anyhow::Result<HashMap<String, String>> {
        let mut result = HashMap::with_capacity(keys.len());
        for (data_id, group, namespace_id) in keys {
            if let Ok(Some(config)) = self.config_find_one(data_id, group, namespace_id).await {
                let group_key = batata_common::build_config_key(data_id, group, namespace_id);
                result.insert(group_key, config.md5);
            }
        }
        Ok(result)
    }
}
