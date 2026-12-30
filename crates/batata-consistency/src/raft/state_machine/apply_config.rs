//! Config-domain apply handlers for the Raft state machine.
//!
//! Split out of `mod.rs` purely for file-size / review hygiene — no
//! behavioral change. These handlers are invoked by `apply_request()`'s
//! top-level match on `RaftRequest` and must be called through a
//! `RocksStateMachine` owning receiver (same as before the move).

use crate::bincode;
use md5::Digest;
use tracing::{debug, error};

use super::RocksStateMachine;
use super::records::{StoredConfig, StoredConfigGray, StoredConfigHistory};
use crate::raft::request::{ConfigDeleteHistoryInfo, ConfigHistoryInfo, RaftResponse};

impl RocksStateMachine {
    /// Publish config and optionally insert history in a single atomic WriteBatch.
    /// This replaces the previous two-step approach (apply_config_publish + apply_config_history_insert)
    /// with a single RocksDB WriteBatch, reducing from 2 fsyncs to 1 and ensuring atomicity.
    /// The op_type (Insert/Update) is determined here from the existing value, removing the
    /// need for a pre-write read in the distributed persistence layer.
    /// `history_id` is supplied by the caller (the Raft log index) rather than
    /// derived from the local clock: the wall-clock millisecond is NOT unique
    /// (two publishes in the same millisecond are routine when clients or tests
    /// run concurrently), and a duplicated id makes
    /// `config_history_find_by_id` return whichever entry comes first in key
    /// order — i.e. the detail of a *different* data_id. The log index is
    /// strictly monotonic and identical on every node. `now_ms` is likewise the
    /// leader's clock captured at propose time: apply() must never call
    /// `Utc::now()` or the replicas would persist byte-different state.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn apply_config_publish_batched(
        &self,
        data_id: &str,
        group: &str,
        tenant: &str,
        content: &str,
        md5: &str,
        history_id: i64,
        config_type: Option<String>,
        app_name: Option<String>,
        tag: Option<String>,
        desc: Option<String>,
        src_user: Option<String>,
        src_ip: Option<String>,
        r#use: Option<String>,
        effect: Option<String>,
        schema: Option<String>,
        encrypted_data_key: Option<String>,
        cas_md5: Option<&str>,
        history: Option<ConfigHistoryInfo>,
        now_ms: i64,
    ) -> RaftResponse {
        let key = Self::config_key(data_id, group, tenant);

        // Single read: fetch existing StoredConfig for CAS check, created_time
        // preservation, and op_type determination (Insert vs Update).
        let existing_stored: Option<StoredConfig> =
            match self.db.get_cf(self.cf_config(), key.as_bytes()) {
                Ok(Some(bytes)) => match bincode::deserialize(&bytes) {
                    Ok(stored) => Some(stored),
                    Err(e) => {
                        return RaftResponse::failure(format!("decode existing config: {}", e));
                    }
                },
                Ok(None) => None,
                Err(e) => {
                    // A read failure must never be treated as "config absent":
                    // that would bypass CAS, mark the write as an Insert and
                    // reset created_time on an existing config.
                    return RaftResponse::failure(format!("read existing config failed: {}", e));
                }
            };

        // CAS (Compare-And-Swap) check
        if let Some(expected_md5) = cas_md5 {
            match &existing_stored {
                Some(existing) => {
                    if existing.md5 != expected_md5 {
                        return RaftResponse::failure(format!(
                            "CAS conflict: expected md5={}, actual md5={}",
                            expected_md5, existing.md5
                        ));
                    }
                }
                None => {
                    if !expected_md5.is_empty() {
                        return RaftResponse::failure(
                            "CAS conflict: config does not exist".to_string(),
                        );
                    }
                }
            }
        }

        // Determine op_type from existing value (eliminates pre-write read in distributed layer)
        let is_update = existing_stored.is_some();

        // Preserve created_time from existing config on update
        let created_time = existing_stored
            .as_ref()
            .map(|c| c.created_time)
            .unwrap_or(now_ms);

        let stored = StoredConfig {
            data_id: data_id.to_string(),
            group: group.to_string(),
            tenant: tenant.to_string(),
            content: content.to_string(),
            md5: md5.to_string(),
            config_type,
            app_name: app_name.clone(),
            config_tags: tag,
            desc,
            r#use,
            effect,
            schema,
            encrypted_data_key: encrypted_data_key.clone(),
            src_user: src_user.clone(),
            src_ip: src_ip.clone(),
            created_time,
            modified_time: now_ms,
        };
        let encoded = match bincode::serialize(&stored) {
            Ok(b) => b,
            Err(e) => return RaftResponse::failure(format!("encode error: {}", e)),
        };

        // Build a single WriteBatch for config + history (1 fsync instead of 2)
        let mut batch = rocksdb::WriteBatch::default();
        batch.put_cf(self.cf_config(), key.as_bytes(), encoded);

        // If history info is provided, add history entry to the same batch.
        // Upstream inserts the "U" row from the OLD ConfigAllInfo plus the new
        // operation's srcIp/srcUser/changeMessage; see
        // `EmbeddedConfigInfoPersistServiceImpl#updateConfigInfo`.
        if let Some(hi) = history {
            let op_type = if hi.op_type.is_empty() {
                if is_update { "U" } else { "I" }.to_string()
            } else {
                hi.op_type
            };
            let incoming_ext: serde_json::Value = hi
                .ext_info
                .as_deref()
                .and_then(|raw| serde_json::from_str(raw).ok())
                .unwrap_or_default();
            let change_message = incoming_ext.get("change_message").cloned();
            let (history_content, history_md5, history_app, history_enc_key, mut ext_info) =
                match &existing_stored {
                    Some(ex) if is_update => (
                        ex.content.clone(),
                        ex.md5.clone(),
                        ex.app_name.clone().unwrap_or_default(),
                        ex.encrypted_data_key.clone().unwrap_or_default(),
                        Self::formal_history_ext_info(ex),
                    ),
                    _ => (
                        content.to_string(),
                        md5.to_string(),
                        app_name.clone().unwrap_or_default(),
                        encrypted_data_key.clone().unwrap_or_default(),
                        incoming_ext,
                    ),
                };
            if let Some(message) = change_message {
                ext_info["change_message"] = message;
            }
            let history_key = Self::config_history_key(data_id, group, tenant, history_id as u64);
            let history = StoredConfigHistory {
                id: history_id,
                data_id: data_id.to_string(),
                group: group.to_string(),
                tenant: tenant.to_string(),
                content: history_content,
                md5: history_md5,
                app_name: history_app,
                src_user: src_user.clone(),
                src_ip: src_ip.clone(),
                op_type,
                publish_type: hi.publish_type.unwrap_or_else(|| "formal".to_string()),
                gray_name: String::new(),
                ext_info: ext_info.to_string(),
                encrypted_data_key: history_enc_key,
                created_time: now_ms,
                modified_time: now_ms,
            };
            let history_encoded = match bincode::serialize(&history) {
                Ok(b) => b,
                Err(e) => return RaftResponse::failure(format!("history encode error: {}", e)),
            };
            batch.put_cf(
                self.cf_config_history(),
                history_key.as_bytes(),
                history_encoded,
            );
        }

        // Assign (or reuse) a persistent numeric config ID in the same
        // atomic batch, matching upstream's stable `config_info.id`.
        if let Err(e) =
            super::config_id::ensure_config_id_ops(&self.db, data_id, group, tenant, &mut batch)
        {
            return RaftResponse::failure(format!("config id allocation failed: {}", e));
        }

        match self.db.write_opt(batch, &self.write_opts) {
            Ok(_) => {
                debug!("Config published: {}", key);
                RaftResponse::success()
            }
            Err(e) => {
                error!("Failed to publish config: {}", e);
                RaftResponse::failure(format!("Failed to publish config: {}", e))
            }
        }
    }

    /// Remove config and optionally insert delete history in a single atomic WriteBatch.
    pub(super) fn apply_config_remove_batched(
        &self,
        data_id: &str,
        group: &str,
        tenant: &str,
        history: Option<Box<ConfigDeleteHistoryInfo>>,
        history_id: i64,
        now_ms: i64,
    ) -> RaftResponse {
        let key = Self::config_key(data_id, group, tenant);

        let mut batch = rocksdb::WriteBatch::default();
        batch.delete_cf(self.cf_config(), key.as_bytes());

        if let Some(hi) = history.map(|b| *b) {
            let history_key = Self::config_history_key(data_id, group, tenant, history_id as u64);
            let history = StoredConfigHistory {
                id: history_id,
                data_id: data_id.to_string(),
                group: group.to_string(),
                tenant: tenant.to_string(),
                content: hi.content,
                md5: hi.md5,
                app_name: hi.app_name,
                src_user: Some(hi.src_user),
                src_ip: Some(hi.src_ip),
                op_type: "D".to_string(),
                publish_type: "formal".to_string(),
                gray_name: String::new(),
                ext_info: hi.ext_info,
                encrypted_data_key: hi.encrypted_data_key,
                created_time: now_ms,
                modified_time: now_ms,
            };
            let encoded = match bincode::serialize(&history) {
                Ok(b) => b,
                Err(e) => return RaftResponse::failure(format!("history encode error: {}", e)),
            };
            batch.put_cf(self.cf_config_history(), history_key.as_bytes(), encoded);
        }

        if let Err(e) =
            super::config_id::delete_config_id_ops(&self.db, data_id, group, tenant, &mut batch)
        {
            return RaftResponse::failure(format!("config id cleanup failed: {}", e));
        }

        match self.db.write_opt(batch, &self.write_opts) {
            Ok(_) => {
                debug!("Config removed: {}", key);
                RaftResponse::success()
            }
            Err(e) => {
                error!("Failed to remove config: {}", e);
                RaftResponse::failure(format!("Failed to remove config: {}", e))
            }
        }
    }

    /// Build gray history `ext_info` (upstream `getExtInfoFromGrayInfo`).
    /// Upstream `ConfigExtInfoUtil.getExtInfoFromAllInfo` for formal config
    /// history rows, built from the pre-update `StoredConfig`.
    fn formal_history_ext_info(ex: &StoredConfig) -> serde_json::Value {
        let mut node = serde_json::Map::new();
        for (key, value) in [
            ("type", ex.config_type.as_deref().unwrap_or("")),
            ("config_tags", ex.config_tags.as_deref().unwrap_or("")),
            ("effect", ex.effect.as_deref().unwrap_or("")),
            ("src_user", ex.src_user.as_deref().unwrap_or("")),
            ("c_desc", ex.desc.as_deref().unwrap_or("")),
            ("c_use", ex.r#use.as_deref().unwrap_or("")),
            ("c_schema", ex.schema.as_deref().unwrap_or("")),
        ] {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                node.insert(
                    key.to_string(),
                    serde_json::Value::String(trimmed.to_string()),
                );
            }
        }
        serde_json::Value::Object(node)
    }

    fn gray_history_ext_info(gray_name: &str, gray_rule: &str, src_user: &str) -> String {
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
        if !gray_rule.trim().is_empty()
            && let Ok(serde_json::Value::Object(parsed)) =
                serde_json::from_str::<serde_json::Value>(gray_rule)
        {
            let mut rule_node = serde_json::Map::new();
            for key in ["type", "expr", "version", "priority"] {
                if let Some(value) = parsed.get(key) {
                    let text = value
                        .as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| value.to_string());
                    rule_node.insert(key.to_string(), serde_json::Value::String(text));
                }
            }
            node.insert(
                "gray_rule".to_string(),
                serde_json::Value::String(serde_json::Value::Object(rule_node).to_string()),
            );
        }
        serde_json::Value::Object(node).to_string()
    }

    // Gray config operations
    #[allow(clippy::too_many_arguments)]
    pub(super) fn apply_config_gray_publish(
        &self,
        data_id: &str,
        group: &str,
        tenant: &str,
        content: &str,
        gray_name: &str,
        gray_rule: &str,
        app_name: Option<String>,
        encrypted_data_key: Option<String>,
        src_user: Option<String>,
        src_ip: Option<String>,
        cas_md5: Option<String>,
        history_id: i64,
        now_ms: i64,
    ) -> RaftResponse {
        let key = Self::config_gray_key(data_id, group, tenant, gray_name);
        let md5_val = const_hex::encode(md5::Md5::digest(content.as_bytes()));

        // Read existing exact gray row once: used for CAS and update history.
        let existing: Option<StoredConfigGray> =
            match self.db.get_cf(self.cf_config_gray(), key.as_bytes()) {
                Ok(Some(bytes)) => match bincode::deserialize::<StoredConfigGray>(&bytes) {
                    Ok(stored) => Some(stored),
                    Err(e) => {
                        return RaftResponse::failure(format!(
                            "Failed to decode existing gray config: {}",
                            e
                        ));
                    }
                },
                Ok(None) => None,
                Err(e) => return RaftResponse::failure(format!("CAS check failed: {}", e)),
            };

        // Upstream `insertOrUpdateGrayCas` inserts a missing row even when
        // casMd5 is supplied; CAS only guards updates of an existing row.
        if let (Some(expected_md5), Some(ex)) = (&cas_md5, &existing)
            && !ex.md5.is_empty()
            && ex.md5 != *expected_md5
        {
            return RaftResponse::failure(format!(
                "CAS conflict: expected md5={}, actual md5={}",
                expected_md5, ex.md5
            ));
        }

        let created_time = existing
            .as_ref()
            .map(|ex| ex.created_time)
            .unwrap_or(now_ms);
        let stored = StoredConfigGray {
            data_id: data_id.to_string(),
            group: group.to_string(),
            tenant: tenant.to_string(),
            content: content.to_string(),
            md5: md5_val.clone(),
            app_name: app_name.clone().unwrap_or_default(),
            gray_name: gray_name.to_string(),
            gray_rule: gray_rule.to_string(),
            encrypted_data_key: encrypted_data_key.clone().unwrap_or_default(),
            src_user: src_user.clone().unwrap_or_default(),
            src_ip: src_ip.clone().unwrap_or_default(),
            created_time,
            modified_time: now_ms,
        };
        let encoded = match bincode::serialize(&stored) {
            Ok(b) => b,
            Err(e) => return RaftResponse::failure(format!("encode error: {}", e)),
        };

        let (history_content, history_md5, history_app, history_enc_key, ext_info) = match &existing
        {
            Some(ex) => (
                ex.content.clone(),
                ex.md5.clone(),
                ex.app_name.clone(),
                ex.encrypted_data_key.clone(),
                Self::gray_history_ext_info(gray_name, &ex.gray_rule, &ex.src_user),
            ),
            None => (
                content.to_string(),
                md5_val,
                app_name.clone().unwrap_or_default(),
                encrypted_data_key.clone().unwrap_or_default(),
                Self::gray_history_ext_info(
                    gray_name,
                    gray_rule,
                    src_user.as_deref().unwrap_or(""),
                ),
            ),
        };
        let history = StoredConfigHistory {
            id: history_id,
            data_id: data_id.to_string(),
            group: group.to_string(),
            tenant: tenant.to_string(),
            content: history_content,
            md5: history_md5,
            app_name: history_app,
            src_user,
            src_ip,
            op_type: if existing.is_some() { "U" } else { "I" }.to_string(),
            publish_type: "gray".to_string(),
            gray_name: gray_name.to_string(),
            ext_info,
            encrypted_data_key: history_enc_key,
            created_time: now_ms,
            modified_time: now_ms,
        };
        let history_encoded = match bincode::serialize(&history) {
            Ok(b) => b,
            Err(e) => return RaftResponse::failure(format!("history encode error: {}", e)),
        };

        let history_key = Self::config_history_key(data_id, group, tenant, history_id as u64);
        let mut batch = rocksdb::WriteBatch::default();
        batch.put_cf(self.cf_config_gray(), key.as_bytes(), encoded);
        batch.put_cf(
            self.cf_config_history(),
            history_key.as_bytes(),
            history_encoded,
        );

        match self.db.write_opt(batch, &self.write_opts) {
            Ok(_) => {
                debug!("Gray config published: {}", key);
                RaftResponse::success()
            }
            Err(e) => {
                error!("Failed to publish gray config: {}", e);
                RaftResponse::failure(format!("Failed to publish gray config: {}", e))
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn apply_config_gray_remove(
        &self,
        data_id: &str,
        group: &str,
        tenant: &str,
        gray_name: &str,
        src_user: &str,
        src_ip: &str,
        history_id: i64,
        now_ms: i64,
    ) -> RaftResponse {
        let cf = self.cf_config_gray();
        let mut batch = rocksdb::WriteBatch::default();
        let mut removed: Vec<StoredConfigGray> = Vec::new();

        // If gray_name is specified, delete only that specific gray config
        if !gray_name.is_empty() {
            let key = Self::config_gray_key(data_id, group, tenant, gray_name);
            match self.db.get_cf(cf, key.as_bytes()) {
                Ok(Some(bytes)) => match bincode::deserialize::<StoredConfigGray>(&bytes) {
                    Ok(existing) => {
                        batch.delete_cf(cf, key.as_bytes());
                        removed.push(existing);
                    }
                    Err(e) => {
                        return RaftResponse::failure(format!(
                            "Failed to decode gray config to remove: {}",
                            e
                        ));
                    }
                },
                Ok(None) => return RaftResponse::success(),
                Err(e) => {
                    return RaftResponse::failure(format!(
                        "Failed to read gray config to remove: {}",
                        e
                    ));
                }
            }
        } else {
            // Scan and delete all gray configs for this data_id/group/tenant
            let prefix = format!("{}@@{}@@{}@@", tenant, group, data_id);
            let iter = self.db.prefix_iterator_cf(cf, prefix.as_bytes());
            for item in iter {
                match item {
                    Ok((key, value)) => {
                        let key_str = String::from_utf8_lossy(&key);
                        if !key_str.starts_with(&prefix) {
                            break;
                        }
                        if let Ok(existing) = bincode::deserialize::<StoredConfigGray>(&value) {
                            removed.push(existing);
                        }
                        batch.delete_cf(cf, key.as_ref());
                    }
                    Err(e) => {
                        error!("Failed to iterate gray configs: {}", e);
                        return RaftResponse::failure(format!(
                            "Failed to iterate gray configs: {}",
                            e
                        ));
                    }
                }
            }
        }

        if removed.is_empty() {
            return RaftResponse::success();
        }

        // Record gray delete history (publish_type=gray, op_type=D) atomically
        // with the deletions. Explicit single-row deletes use the log index as
        // the history id; multi-row extension deletes derive unique ids.
        for (index, existing) in removed.iter().enumerate() {
            let history_id = if removed.len() == 1 {
                history_id
            } else {
                history_id.saturating_mul(64).saturating_add(index as i64)
            };
            let history = StoredConfigHistory {
                id: history_id,
                data_id: data_id.to_string(),
                group: group.to_string(),
                tenant: tenant.to_string(),
                content: existing.content.clone(),
                md5: existing.md5.clone(),
                app_name: existing.app_name.clone(),
                src_user: Some(src_user.to_string()),
                src_ip: Some(src_ip.to_string()),
                op_type: "D".to_string(),
                publish_type: "gray".to_string(),
                gray_name: existing.gray_name.clone(),
                ext_info: Self::gray_history_ext_info(
                    &existing.gray_name,
                    &existing.gray_rule,
                    &existing.src_user,
                ),
                encrypted_data_key: existing.encrypted_data_key.clone(),
                created_time: now_ms,
                modified_time: now_ms,
            };
            let history_key = Self::config_history_key(data_id, group, tenant, history_id as u64);
            let encoded = match bincode::serialize(&history) {
                Ok(b) => b,
                Err(e) => {
                    return RaftResponse::failure(format!("history encode error: {}", e));
                }
            };
            batch.put_cf(self.cf_config_history(), history_key.as_bytes(), encoded);
        }

        match self.db.write_opt(batch, &self.write_opts) {
            Ok(_) => {
                debug!(
                    "Gray configs removed for {}/{}/{}: {} entries",
                    tenant,
                    group,
                    data_id,
                    removed.len()
                );
                RaftResponse::success()
            }
            Err(e) => {
                error!("Failed to remove gray configs: {}", e);
                RaftResponse::failure(format!("Failed to remove gray configs: {}", e))
            }
        }
    }

    // Config history operations
    #[allow(clippy::too_many_arguments)]
    pub(super) fn apply_config_history_insert(
        &self,
        id: i64,
        data_id: &str,
        group: &str,
        tenant: &str,
        content: &str,
        md5: &str,
        app_name: Option<String>,
        src_user: Option<String>,
        src_ip: Option<String>,
        op_type: &str,
        publish_type: Option<String>,
        gray_name: Option<String>,
        ext_info: Option<String>,
        encrypted_data_key: Option<String>,
        created_time: i64,
        last_modified_time: i64,
    ) -> RaftResponse {
        let key = Self::config_history_key(data_id, group, tenant, id as u64);
        let stored = StoredConfigHistory {
            id,
            data_id: data_id.to_string(),
            group: group.to_string(),
            tenant: tenant.to_string(),
            content: content.to_string(),
            md5: md5.to_string(),
            app_name: app_name.unwrap_or_default(),
            src_user,
            src_ip,
            op_type: op_type.to_string(),
            publish_type: publish_type.unwrap_or_else(|| "formal".to_string()),
            gray_name: gray_name.unwrap_or_default(),
            ext_info: ext_info.unwrap_or_default(),
            encrypted_data_key: encrypted_data_key.unwrap_or_default(),
            created_time,
            modified_time: last_modified_time,
        };
        let encoded = match bincode::serialize(&stored) {
            Ok(b) => b,
            Err(e) => return RaftResponse::failure(format!("encode error: {}", e)),
        };

        match self.db.put_cf_opt(
            self.cf_config_history(),
            key.as_bytes(),
            encoded,
            &self.write_opts,
        ) {
            Ok(_) => {
                debug!("Config history inserted: {}", key);
                RaftResponse::success()
            }
            Err(e) => {
                error!("Failed to insert config history: {}", e);
                RaftResponse::failure(format!("Failed to insert config history: {}", e))
            }
        }
    }

    // Config tags operations - tags are stored as comma-separated in the config entry
    /// Update metadata fields in-place without appending a history record,
    /// matching upstream `updateConfigInfoMetadata` (only non-null fields are
    /// updated, and `gmt_modified` is refreshed).
    pub(super) fn apply_config_metadata_update(
        &self,
        data_id: &str,
        group: &str,
        tenant: &str,
        desc: Option<&str>,
        config_tags: Option<&str>,
        now_ms: i64,
    ) -> RaftResponse {
        let key = Self::config_key(data_id, group, tenant);
        let mut stored: StoredConfig = match self.db.get_cf(self.cf_config(), key.as_bytes()) {
            Ok(Some(bytes)) => match bincode::deserialize(&bytes) {
                Ok(s) => s,
                Err(e) => return RaftResponse::failure(format!("decode error: {}", e)),
            },
            _ => {
                return RaftResponse::failure(format!(
                    "config is not found for dataId={}, group={}",
                    data_id, group
                ));
            }
        };
        if let Some(desc) = desc {
            stored.desc = Some(desc.to_string());
        }
        if let Some(config_tags) = config_tags {
            stored.config_tags = Some(config_tags.to_string());
        }
        stored.modified_time = now_ms;

        let encoded = match bincode::serialize(&stored) {
            Ok(b) => b,
            Err(e) => return RaftResponse::failure(format!("encode error: {}", e)),
        };
        match self
            .db
            .put_cf_opt(self.cf_config(), key.as_bytes(), encoded, &self.write_opts)
        {
            Ok(_) => {
                debug!("Config metadata updated: {}", key);
                RaftResponse::success()
            }
            Err(e) => {
                error!("Failed to update config metadata: {}", e);
                RaftResponse::failure(format!("Failed to update config metadata: {}", e))
            }
        }
    }

    pub(super) fn apply_config_tags_update(
        &self,
        data_id: &str,
        group: &str,
        tenant: &str,
        tag: &str,
        now_ms: i64,
    ) -> RaftResponse {
        let key = Self::config_key(data_id, group, tenant);

        let mut stored: StoredConfig = match self.db.get_cf(self.cf_config(), key.as_bytes()) {
            Ok(Some(bytes)) => match bincode::deserialize(&bytes) {
                Ok(s) => s,
                Err(e) => return RaftResponse::failure(format!("decode error: {}", e)),
            },
            _ => return RaftResponse::failure("Config not found for tag update"),
        };
        stored.config_tags = Some(tag.to_string());
        stored.modified_time = now_ms;

        let encoded = match bincode::serialize(&stored) {
            Ok(b) => b,
            Err(e) => return RaftResponse::failure(format!("encode error: {}", e)),
        };
        match self
            .db
            .put_cf_opt(self.cf_config(), key.as_bytes(), encoded, &self.write_opts)
        {
            Ok(_) => {
                debug!("Config tags updated: {}", key);
                RaftResponse::success()
            }
            Err(e) => {
                error!("Failed to update config tags: {}", e);
                RaftResponse::failure(format!("Failed to update config tags: {}", e))
            }
        }
    }

    pub(super) fn apply_config_tags_delete(
        &self,
        data_id: &str,
        group: &str,
        tenant: &str,
        _tag: &str,
        now_ms: i64,
    ) -> RaftResponse {
        let key = Self::config_key(data_id, group, tenant);

        let mut stored: StoredConfig = match self.db.get_cf(self.cf_config(), key.as_bytes()) {
            Ok(Some(bytes)) => match bincode::deserialize(&bytes) {
                Ok(s) => s,
                Err(e) => return RaftResponse::failure(format!("decode error: {}", e)),
            },
            _ => return RaftResponse::failure("Config not found for tag delete"),
        };
        stored.config_tags = Some(String::new());
        stored.modified_time = now_ms;

        let encoded = match bincode::serialize(&stored) {
            Ok(b) => b,
            Err(e) => return RaftResponse::failure(format!("encode error: {}", e)),
        };
        match self
            .db
            .put_cf_opt(self.cf_config(), key.as_bytes(), encoded, &self.write_opts)
        {
            Ok(_) => {
                debug!("Config tags deleted: {}", key);
                RaftResponse::success()
            }
            Err(e) => {
                error!("Failed to delete config tags: {}", e);
                RaftResponse::failure(format!("Failed to delete config tags: {}", e))
            }
        }
    }
}
