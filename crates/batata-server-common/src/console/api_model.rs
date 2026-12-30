// Console API configuration model types
// These are the nested/composed types used by console API handlers for JSON responses.
// They differ from the flat persistence types by using nested composition with #[serde(flatten)].

use std::fmt::{Display, Formatter};
use std::str::FromStr;

use serde::{Deserialize, Serialize};

// Basic configuration information structure
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Configuration for `ConfigBasicInfo`.
pub struct ConfigBasicInfo {
    /// The config ID, encoded as a JSON string like upstream Nacos.
    #[serde(with = "batata_api::serde_ext::string_i64")]
    pub id: i64,
    /// The namespace the config belongs to.
    pub namespace_id: String,
    /// The group the config belongs to.
    pub group_name: String,
    /// The data ID of the config.
    pub data_id: String,
    /// The MD5 checksum of the config content. Upstream Jackson emits JSON
    /// `null` when unset (for example `ConfigHistoryRowMapper`, the v3 admin
    /// history list row mapper, never populates `md5`).
    #[serde(default, with = "batata_api::serde_ext::nullable_string")]
    pub md5: String,
    /// The config content type.
    #[serde(default, with = "batata_api::serde_ext::nullable_string")]
    pub r#type: String,
    /// The associated application name. Upstream emits `""` when unset.
    #[serde(default)]
    pub app_name: String,
    /// The creation time in milliseconds.
    pub create_time: i64,
    /// The last modification time in milliseconds.
    pub modify_time: i64,
    /// The config description.
    #[serde(default, with = "batata_api::serde_ext::nullable_string")]
    pub desc: String,
    /// Comma-separated config tags.
    #[serde(default, with = "batata_api::serde_ext::nullable_string")]
    pub config_tags: String,
}

impl From<batata_persistence::ConfigStorageData> for ConfigBasicInfo {
    fn from(value: batata_persistence::ConfigStorageData) -> Self {
        Self {
            id: value.id,
            namespace_id: value.tenant,
            group_name: value.group,
            data_id: value.data_id,
            md5: value.md5,
            r#type: value.config_type,
            app_name: value.app_name,
            create_time: value.created_time,
            modify_time: value.modified_time,
            desc: value.desc,
            config_tags: value.config_tags,
        }
    }
}

/// Read a textual field from history `ext_info`.
///
/// Upstream `ConfigExtInfoUtil.getSchemaFromExtInfo` reads `c_schema` (and
/// `ConfigHistoryDetailInfo.schema` exposes it); `ResponseUtil` never populates
/// `type`/`desc`/`configTags` on history DTOs, so those remain JSON null.
fn history_ext_string(ext_info: &str, key: &str) -> String {
    let ext: serde_json::Value = serde_json::from_str(ext_info).unwrap_or_default();
    ext.get(key)
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_string()
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Configuration for `ConfigDetailInfo`.
pub struct ConfigDetailInfo {
    #[serde(flatten)]
    /// The basic config information.
    pub config_basic_info: ConfigBasicInfo,
    /// The config content.
    pub content: String,
    /// The encrypted data key. Upstream `ConfigControllerV3#publishConfig`
    /// stores `EncryptionHandler.encryptHandler`'s empty string on formal
    /// configs (JSON `""`), whereas `config_info_gray.encrypted_data_key`
    /// defaults to SQL NULL (JSON `null`). `Option` preserves that distinction.
    #[serde(default)]
    pub encrypted_data_key: Option<String>,
    /// The user who created the config.
    #[serde(default, with = "batata_api::serde_ext::nullable_string")]
    pub create_user: String,
    /// The IP the config was created from.
    #[serde(default, with = "batata_api::serde_ext::nullable_string")]
    pub create_ip: String,
    /// The config schema.
    #[serde(default, with = "batata_api::serde_ext::nullable_string")]
    pub schema: String,
}

impl From<batata_persistence::ConfigStorageData> for ConfigDetailInfo {
    fn from(value: batata_persistence::ConfigStorageData) -> Self {
        Self {
            config_basic_info: ConfigBasicInfo {
                id: value.id,
                namespace_id: value.tenant,
                group_name: value.group,
                data_id: value.data_id,
                md5: value.md5,
                r#type: value.config_type,
                app_name: value.app_name,
                create_time: value.created_time,
                modify_time: value.modified_time,
                desc: value.desc,
                config_tags: value.config_tags,
            },
            content: value.content,
            encrypted_data_key: Some(value.encrypted_data_key),
            create_user: value.src_user,
            create_ip: value.src_ip,
            schema: value.schema,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Configuration for `ConfigGrayInfo`.
pub struct ConfigGrayInfo {
    #[serde(flatten)]
    /// The underlying config detail.
    pub config_detail_info: ConfigDetailInfo,
    /// The name of the gray release.
    pub gray_name: String,
    /// The gray rule expression.
    pub gray_rule: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Configuration for `ConfigHistoryBasicInfo`.
pub struct ConfigHistoryBasicInfo {
    #[serde(flatten)]
    /// The basic config information at the time of the change.
    pub config_basic_info: ConfigBasicInfo,
    /// The IP the operation originated from.
    #[serde(default, with = "batata_api::serde_ext::nullable_string")]
    pub src_ip: String,
    /// The user who performed the operation.
    #[serde(default, with = "batata_api::serde_ext::nullable_string")]
    pub src_user: String,
    /// The operation type (e.g. insert, update, delete).
    #[serde(default, with = "batata_api::serde_ext::nullable_string")]
    pub op_type: String,
    /// The publish type (formal or gray).
    #[serde(default, with = "batata_api::serde_ext::nullable_string")]
    pub publish_type: String,
}

impl From<batata_persistence::ConfigHistoryStorageData> for ConfigHistoryBasicInfo {
    fn from(value: batata_persistence::ConfigHistoryStorageData) -> Self {
        Self {
            config_basic_info: ConfigBasicInfo {
                id: value.id,
                namespace_id: value.tenant,
                group_name: value.group,
                data_id: value.data_id,
                // Upstream `ConfigRowMapperInjector.HISTORY_LIST_ROW_MAPPER`
                // never maps `md5`; only `HISTORY_DETAIL_ROW_MAPPER` does.
                md5: String::default(),
                r#type: String::default(),
                app_name: value.app_name,
                create_time: value.created_time,
                modify_time: value.modified_time,
                // Upstream ResponseUtil.transferToConfigHistoryBasicInfo never
                // populates type/desc/configTags on history DTOs.
                desc: String::default(),
                config_tags: String::default(),
            },
            src_ip: value.src_ip,
            src_user: value.src_user,
            op_type: value.op_type,
            publish_type: value.publish_type,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Configuration for `ConfigHistoryDetailInfo`.
pub struct ConfigHistoryDetailInfo {
    #[serde(flatten)]
    /// The basic history information.
    pub config_history_basic_info: ConfigHistoryBasicInfo,
    /// The config content at the time of the change.
    pub content: String,
    /// The encrypted data key.
    pub encrypted_data_key: String,
    /// The gray release name, if applicable.
    pub gray_name: String,
    /// Extended information about the change.
    pub ext_info: String,
    /// Schema text from `ext_info["c_schema"]` (Nacos 3.3.1).
    #[serde(default, with = "batata_api::serde_ext::nullable_string")]
    pub schema: String,
    /// Optional publish operation message (Nacos 3.3.1), emitted as JSON null
    /// when absent to match Jackson default inclusion.
    #[serde(default)]
    pub change_message: Option<String>,
}

impl From<batata_persistence::ConfigHistoryStorageData> for ConfigHistoryDetailInfo {
    fn from(value: batata_persistence::ConfigHistoryStorageData) -> Self {
        let schema = history_ext_string(&value.ext_info, "c_schema");
        Self {
            config_history_basic_info: ConfigHistoryBasicInfo {
                config_basic_info: ConfigBasicInfo {
                    id: value.id,
                    namespace_id: value.tenant,
                    group_name: value.group,
                    data_id: value.data_id,
                    md5: value.md5,
                    r#type: String::default(),
                    app_name: value.app_name,
                    create_time: value.created_time,
                    modify_time: value.modified_time,
                    desc: String::default(),
                    config_tags: String::default(),
                },
                src_ip: value.src_ip,
                src_user: value.src_user,
                op_type: value.op_type,
                publish_type: value.publish_type,
            },
            content: value.content,
            encrypted_data_key: value.encrypted_data_key,
            gray_name: value.gray_name,
            ext_info: value.ext_info.clone(),
            schema,
            change_message: serde_json::from_str::<serde_json::Value>(&value.ext_info)
                .ok()
                .and_then(|json| {
                    json.get("change_message")
                        .and_then(|message| message.as_str().map(str::to_string))
                }),
        }
    }
}

/// Import operation result summary
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportResult {
    /// The number of successfully imported configs.
    pub success_count: u32,
    /// The number of skipped configs.
    pub skip_count: u32,
    /// The number of failed configs.
    pub fail_count: u32,
    /// Details of the failed items.
    pub fail_data: Vec<ImportFailItem>,
}

/// Details of a failed import item
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportFailItem {
    /// The data ID of the failed config.
    pub data_id: String,
    /// The group of the failed config.
    pub group: String,
    /// The failure reason.
    pub reason: String,
}

/// One source config selected for a clone operation.
///
/// Upstream `SameNamespaceCloneConfigBean` carries `cfgId`, `dataId` and
/// `group`. batata's embedded backend has no integer config ids (it reports
/// `id: 0`), so `dataId`/`group` are the authoritative identity and must be
/// passed all the way down to the datasource for a natural-key fallback.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloneConfigInfo {
    /// The integer id (0 when the backend does not expose one).
    ///
    /// Upstream `SameNamespaceCloneConfigBean.cfgId` is a Java `Long`, so a
    /// numeric string from a Nacos client is coerced just like a JSON number.
    #[serde(default, with = "batata_api::serde_ext::flex_i64")]
    pub cfg_id: i64,
    /// The config data id.
    #[serde(default)]
    pub data_id: String,
    /// The config group.
    #[serde(default)]
    pub group: String,
}

/// Import conflict resolution policy
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum SameConfigPolicy {
    /// Stop import on first conflict
    #[default]
    Abort,
    /// Skip conflicting configs, continue with others
    Skip,
    /// Overwrite existing configs with imported data
    Overwrite,
}

impl Display for SameConfigPolicy {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            SameConfigPolicy::Abort => write!(f, "ABORT"),
            SameConfigPolicy::Skip => write!(f, "SKIP"),
            SameConfigPolicy::Overwrite => write!(f, "OVERWRITE"),
        }
    }
}

impl FromStr for SameConfigPolicy {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_uppercase().as_str() {
            "ABORT" => Ok(SameConfigPolicy::Abort),
            "SKIP" => Ok(SameConfigPolicy::Skip),
            "OVERWRITE" => Ok(SameConfigPolicy::Overwrite),
            _ => Err(format!(
                "Invalid policy: {}. Valid values: ABORT, SKIP, OVERWRITE",
                s
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn basic_info_emits_upstream_string_id_and_inherited_fields() {
        let info = ConfigBasicInfo {
            id: 862_926_428_394_491_904,
            desc: "hello".to_string(),
            config_tags: "a,b".to_string(),
            ..Default::default()
        };
        let json = serde_json::to_string(&info).unwrap();
        assert!(
            json.contains(r#""id":"862926428394491904""#),
            "large ids must stay exact on the wire"
        );
        assert!(json.contains(r#""desc":"hello""#));
        assert!(json.contains(r#""configTags":"a,b""#));

        let decoded: ConfigBasicInfo = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded.id, info.id);
        assert_eq!(decoded.desc, info.desc);
        assert_eq!(decoded.config_tags, info.config_tags);
    }

    #[test]
    fn detail_info_flattens_inherited_fields_only_once() {
        let detail = ConfigDetailInfo {
            config_basic_info: ConfigBasicInfo {
                id: 7,
                data_id: "d.yml".to_string(),
                desc: "desc".to_string(),
                config_tags: "tag1".to_string(),
                ..Default::default()
            },
            content: "k: v".to_string(),
            ..Default::default()
        };
        let json = serde_json::to_string(&detail).unwrap();
        assert_eq!(json.matches(r#""desc":"#).count(), 1);
        assert_eq!(json.matches(r#""configTags":"#).count(), 1);

        let decoded: ConfigDetailInfo = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded.config_basic_info.desc, "desc");
        assert_eq!(decoded.config_basic_info.config_tags, "tag1");
    }

    #[test]
    fn history_ext_string_reads_upstream_c_schema_key() {
        let ext = r#"{"c_desc":"old desc","config_tags":"t1,t2","c_schema":"$schema"}"#;
        assert_eq!(history_ext_string(ext, "c_schema"), "$schema");
        assert_eq!(history_ext_string(ext, "c_desc"), "old desc");
    }

    #[test]
    fn history_ext_string_falls_back_on_invalid_ext_info() {
        assert_eq!(history_ext_string("not json", "c_schema"), String::new());
        assert_eq!(
            history_ext_string(r#"{"c_schema":123}"#, "c_schema"),
            String::new()
        );
    }

    #[test]
    fn clone_config_info_accepts_numeric_string_cfg_id() {
        let from_string: CloneConfigInfo =
            serde_json::from_str(r#"{"cfgId":"42","dataId":"d","group":"g"}"#).unwrap();
        let from_number: CloneConfigInfo =
            serde_json::from_str(r#"{"cfgId":42,"dataId":"d","group":"g"}"#).unwrap();
        assert_eq!(from_string.cfg_id, 42);
        assert_eq!(from_number.cfg_id, 42);
        assert_eq!(
            serde_json::to_value(&from_string).unwrap()["cfgId"],
            serde_json::json!(42)
        );
    }

    #[test]
    fn storage_conversions_preserve_inherited_metadata() {
        use batata_persistence::{ConfigHistoryStorageData, ConfigStorageData};

        let storage = ConfigStorageData {
            id: 5,
            desc: "storage desc".to_string(),
            config_tags: "s1,s2".to_string(),
            ..Default::default()
        };
        let basic: ConfigBasicInfo = storage.clone().into();
        assert_eq!(basic.desc, "storage desc");
        assert_eq!(basic.config_tags, "s1,s2");
        let detail: ConfigDetailInfo = storage.into();
        assert_eq!(detail.config_basic_info.desc, "storage desc");
        assert_eq!(detail.config_basic_info.config_tags, "s1,s2");
        let detail_wire = serde_json::to_value(&detail).unwrap();
        assert_eq!(
            detail_wire["encryptedDataKey"], "",
            "unencrypted config detail must emit upstream empty string"
        );

        let history = ConfigHistoryStorageData {
            md5: "abc123".to_string(),
            ext_info: r#"{"c_desc":"old desc","config_tags":"h1","c_schema":"v1"}"#.to_string(),
            ..Default::default()
        };
        let basic: ConfigBasicInfo =
            ConfigHistoryBasicInfo::from(history.clone()).config_basic_info;
        // Upstream ResponseUtil leaves type/desc/configTags null on history DTOs.
        assert_eq!(basic.desc, "");
        assert_eq!(basic.config_tags, "");
        let basic_wire = serde_json::to_value(&basic).unwrap();
        assert!(
            basic_wire.get("md5").is_some_and(|v| v.is_null()),
            "upstream history list omits md5 from its row mapper: {basic_wire}"
        );
        let decoded: ConfigBasicInfo = serde_json::from_str(
            r#"{"id":"42","namespaceId":"public","groupName":"DEFAULT_GROUP","dataId":"d","md5":null,"type":null,"appName":"","createTime":0,"modifyTime":0,"desc":null,"configTags":null}"#,
        )
        .unwrap();
        assert_eq!(decoded.md5, "");
        let detail: ConfigHistoryDetailInfo = history.into();
        assert_eq!(detail.schema, "v1");
        let wire = serde_json::to_value(&detail).unwrap();
        assert!(wire.get("desc").is_some_and(|v| v.is_null()));
        assert!(wire.get("configTags").is_some_and(|v| v.is_null()));
        assert!(wire.get("changeMessage").is_some_and(|v| v.is_null()));
        assert_eq!(wire["md5"], "abc123", "history detail maps md5");
        assert_eq!(wire["schema"], "v1");
    }
}
