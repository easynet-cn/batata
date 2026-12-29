// Configuration data models and structures
// This file defines various data structures for configuration management operations

use batata_common::datetime::DateTimeExt;
use batata_common::datetime::NaiveDateTimeExt;
use std::{
    collections::HashMap,
    fmt::{Display, Formatter},
    str::FromStr,
};

use serde::{Deserialize, Serialize};

use batata_persistence::entity;

/// Maximum allowed length of an optional publish operation message, counted in
/// Unicode scalar values (`String::chars()`), matching Java `codePointCount`.
pub const MAX_CHANGE_MESSAGE_CODE_POINTS: usize = 512;

/// Validate and normalize the optional publish message introduced in Nacos
/// 3.3.1 (#10978). All-whitespace messages are treated as absent; longer
/// messages are rejected with the upstream validation error text.
pub fn normalize_change_message(message: Option<String>) -> Result<Option<String>, String> {
    let Some(message) = message else {
        return Ok(None);
    };
    if message.chars().count() > MAX_CHANGE_MESSAGE_CODE_POINTS {
        return Err(format!(
            "changeMessage must not exceed {MAX_CHANGE_MESSAGE_CODE_POINTS} Unicode code points"
        ));
    }
    if message.chars().all(char::is_whitespace) {
        return Ok(None);
    }
    Ok(Some(message))
}

/// Read the operation message from a history `ext_info` JSON blob written by
/// [`with_change_message`].
pub fn change_message_from_ext_info(ext_info: &str) -> Option<String> {
    if ext_info.is_empty() {
        return None;
    }
    serde_json::from_str::<serde_json::Value>(ext_info)
        .ok()
        .and_then(|value| value.get("change_message")?.as_str().map(str::to_string))
}

/// Attach an operation message to history `ext_info` without dropping existing
/// metadata keys.
pub fn with_change_message(ext_info: &mut serde_json::Value, message: Option<&str>) {
    if let (Some(message), Some(object)) = (message, ext_info.as_object_mut()) {
        object.insert(
            "change_message".to_string(),
            serde_json::Value::String(message.to_string()),
        );
    }
}

// Form structure for configuration creation/update requests
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
/// `ConfigForm` data model.
pub struct ConfigForm {
    /// The `data_id` value.
    pub data_id: String,
    /// The `group_name` value.
    pub group_name: String,
    /// The `namespace_id` value.
    pub namespace_id: String,
    /// The `content` value.
    pub content: String,
    /// The `tag` value.
    pub tag: Option<String>,
    /// The `app_name` value.
    pub app_name: String,
    /// The `src_user` value.
    pub src_user: Option<String>,
    /// The `config_tags` value.
    pub config_tags: String,
    /// The `encrypted_data_key` value.
    pub encrypted_data_key: Option<String>,
    /// The `gray_name` value.
    pub gray_name: Option<String>,
    /// The `gray_rule_exp` value.
    pub gray_rule_exp: Option<String>,
    /// The `gray_version` value.
    pub gray_version: Option<String>,
    /// The `gray_priority` value.
    pub gray_priority: Option<i32>,
    /// The `desc` value. Upstream `ConfigForm.desc` is nullable: omitted means
    /// "do not change" on update, while `Some("")` explicitly clears it.
    #[serde(default)]
    pub desc: Option<String>,
    /// The usage description of the configuration.
    pub r#use: Option<String>,
    /// The `effect` value.
    pub effect: Option<String>,
    /// The configuration type (for example, `yaml`, `json`, or `properties`).
    pub r#type: String,
    /// The `schema` value.
    pub schema: Option<String>,
    /// Optional publish operation message (Nacos 3.3.1).
    pub change_message: Option<String>,
}

// Request metadata for configuration operations
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// `ConfigRequestInfo` data model.
pub struct ConfigRequestInfo {
    /// The `src_ip` value.
    pub src_ip: String,
    /// The `src_type` value.
    pub src_type: String,
    /// The `request_ip_app` value.
    pub request_ip_app: String,
    /// The `beta_ips` value.
    pub beta_ips: String,
    /// The `cas_md5` value.
    pub cas_md5: String,
    /// The `namespace_transferred` value.
    pub namespace_transferred: String,
    /// The `update_for_exist` value.
    pub update_for_exist: bool,
}

// Base configuration information structure
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// `ConfigInfoBase` data model.
pub struct ConfigInfoBase {
    /// The `id` value. Upstream `ConfigInfoBase` uses `@JsonFormat(shape = STRING)`.
    #[serde(with = "batata_api::serde_ext::string_i64")]
    pub id: i64,
    /// The `data_id` value.
    pub data_id: String,
    /// The `group` value.
    pub group: String,
    /// The `content` value.
    pub content: String,
    /// The `md5` value.
    pub md5: String,
    /// The `encrypted_data_key` value.
    pub encrypted_data_key: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// `ConfigInfo` data model.
pub struct ConfigInfo {
    #[serde(flatten)]
    /// The `config_info_base` value.
    pub config_info_base: ConfigInfoBase,
    /// The `tenant` value.
    pub tenant: String,
    /// The `app_name` value.
    pub app_name: String,
    /// The configuration type (for example, `yaml`, `json`, or `properties`).
    pub r#type: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// `ConfigAllInfo` data model.
pub struct ConfigAllInfo {
    #[serde(flatten)]
    /// The `config_info` value.
    pub config_info: ConfigInfo,
    /// The `create_time` value.
    pub create_time: i64,
    /// The `modify_time` value.
    pub modify_time: i64,
    /// The `create_user` value.
    pub create_user: String,
    /// The `create_ip` value.
    pub create_ip: String,
    /// The `desc` value.
    pub desc: String,
    /// The usage description of the configuration.
    pub r#use: String,
    /// The `effect` value.
    pub effect: String,
    /// The `schema` value.
    pub schema: String,
    /// The `config_tags` value.
    pub config_tags: String,
}

impl From<entity::config_info::Model> for ConfigAllInfo {
    fn from(value: entity::config_info::Model) -> Self {
        Self {
            config_info: ConfigInfo {
                config_info_base: ConfigInfoBase {
                    id: value.id,
                    data_id: value.data_id,
                    group: value.group_id.unwrap_or_default(),
                    content: value.content.unwrap_or_default(),
                    md5: value.md5.unwrap_or_default(),
                    encrypted_data_key: value.encrypted_data_key.unwrap_or_default(),
                },
                tenant: value.tenant_id.unwrap_or_default(),
                app_name: value.app_name.unwrap_or_default(),
                r#type: value.r#type.unwrap_or_default(),
            },
            create_time: value
                .gmt_create
                .unwrap_or_else(batata_common::datetime::default_naive)
                .and_utc()
                .timestamp_millis(),
            modify_time: value
                .gmt_modified
                .unwrap_or_else(batata_common::datetime::default_naive)
                .and_utc()
                .timestamp_millis(),
            create_user: value.src_user.unwrap_or_default(),
            create_ip: value.src_ip.unwrap_or_default(),
            desc: value.c_desc.unwrap_or_default(),
            r#use: value.c_use.unwrap_or_default(),
            effect: value.effect.unwrap_or_default(),
            schema: value.c_schema.unwrap_or_default(),
            config_tags: String::default(),
        }
    }
}

impl From<batata_persistence::ConfigStorageData> for ConfigAllInfo {
    fn from(value: batata_persistence::ConfigStorageData) -> Self {
        Self {
            config_info: ConfigInfo {
                config_info_base: ConfigInfoBase {
                    id: value.id,
                    data_id: value.data_id,
                    group: value.group,
                    content: value.content,
                    md5: value.md5,
                    encrypted_data_key: value.encrypted_data_key,
                },
                tenant: value.tenant,
                app_name: value.app_name,
                r#type: value.config_type,
            },
            create_time: value.created_time,
            modify_time: value.modified_time,
            create_user: value.src_user,
            create_ip: value.src_ip,
            desc: value.desc,
            r#use: value.r#use,
            effect: value.effect,
            schema: value.schema,
            config_tags: value.config_tags,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// `ConfigInfoGrayWrapper` data model.
pub struct ConfigInfoGrayWrapper {
    #[serde(flatten)]
    /// The `config_info` value.
    pub config_info: ConfigInfo,
    /// The `last_modified` value.
    pub last_modified: i64,
    /// The `gray_name` value.
    pub gray_name: String,
    /// The `gray_rule` value.
    pub gray_rule: String,
    /// The `src_user` value.
    pub src_user: String,
}

impl From<entity::config_info_gray::Model> for ConfigInfoGrayWrapper {
    fn from(value: entity::config_info_gray::Model) -> Self {
        Self {
            config_info: ConfigInfo {
                config_info_base: ConfigInfoBase {
                    id: value.id,
                    data_id: value.data_id,
                    group: value.group_id,
                    content: value.content,
                    md5: value.md5.unwrap_or_default(),
                    encrypted_data_key: value.encrypted_data_key,
                },
                tenant: value.tenant_id.unwrap_or_default(),
                app_name: value.app_name.unwrap_or_default(),
                r#type: "".to_string(),
            },
            last_modified: 0,
            gray_name: value.gray_name,
            gray_rule: value.gray_rule,
            src_user: value.src_user.unwrap_or_default(),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// `ConfigListenerInfo` data model.
pub struct ConfigListenerInfo {
    /// The `query_type` value.
    pub query_type: String,
    /// The `listeners_status` value.
    pub listeners_status: HashMap<String, String>,
}

impl ConfigListenerInfo {
    /// Query type: config listener.
    pub const QUERY_TYPE_CONFIG: &str = "config";
    /// Query type: IP listener.
    pub const QUERY_TYPE_IP: &str = "ip";
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// `ConfigHistoryInfo` data model.
pub struct ConfigHistoryInfo {
    /// The `id` value. Upstream `ConfigHistoryInfo` uses `@JsonFormat(shape = STRING)`.
    #[serde(with = "batata_api::serde_ext::string_i64")]
    pub id: i64,
    /// The `last_id` value.
    pub last_id: i64,
    /// The `data_id` value.
    pub data_id: String,
    /// The `group` value.
    pub group: String,
    /// The `tenant` value.
    pub tenant: String,
    /// The `app_name` value.
    pub app_name: String,
    /// The `md5` value.
    pub md5: String,
    /// The `content` value.
    pub content: String,
    /// The `src_ip` value.
    pub src_ip: String,
    /// The `src_user` value.
    pub src_user: String,
    /// The `op_type` value.
    pub op_type: String,
    /// The `publish_type` value.
    pub publish_type: String,
    /// The `gray_name` value.
    pub gray_name: String,
    /// The `ext_info` value.
    pub ext_info: String,
    /// The `created_time` value.
    pub created_time: i64,
    /// The `last_modified_time` value.
    pub last_modified_time: i64,
    /// The `encrypted_data_key` value.
    pub encrypted_data_key: String,
}

impl From<entity::his_config_info::Model> for ConfigHistoryInfo {
    fn from(value: entity::his_config_info::Model) -> Self {
        Self {
            id: value.nid,
            last_id: -1,
            data_id: value.data_id,
            group: value.group_id,
            tenant: value.tenant_id.unwrap_or_default(),
            app_name: value.app_name.unwrap_or_default(),
            md5: value.md5.unwrap_or_default(),
            content: value.content,
            src_ip: value.src_ip.unwrap_or_default(),
            src_user: value.src_user.unwrap_or_default(),
            op_type: value.op_type.unwrap_or_default(),
            publish_type: value.publish_type.unwrap_or_default(),
            gray_name: value.gray_name.unwrap_or_default(),
            ext_info: value.ext_info.unwrap_or_default(),
            created_time: value.gmt_create.and_utc().timestamp_millis(),
            last_modified_time: value.gmt_modified.and_utc().timestamp_millis(),
            encrypted_data_key: value.encrypted_data_key,
        }
    }
}

impl From<&entity::his_config_info::Model> for ConfigHistoryInfo {
    fn from(value: &entity::his_config_info::Model) -> Self {
        Self {
            id: value.nid,
            last_id: -1,
            data_id: value.data_id.to_string(),
            group: value.group_id.to_string(),
            tenant: value.tenant_id.clone().unwrap_or_default(),
            app_name: value.app_name.clone().unwrap_or_default(),
            md5: value.md5.clone().unwrap_or_default(),
            content: value.content.to_string(),
            src_ip: value.src_ip.clone().unwrap_or_default(),
            src_user: value.src_user.clone().unwrap_or_default(),
            op_type: value.op_type.clone().unwrap_or_default(),
            publish_type: value.publish_type.clone().unwrap_or_default(),
            gray_name: value.gray_name.clone().unwrap_or_default(),
            ext_info: value.ext_info.clone().unwrap_or_default(),
            created_time: value.gmt_create.and_utc().timestamp_millis(),
            last_modified_time: value.gmt_modified.and_utc().timestamp_millis(),
            encrypted_data_key: value.encrypted_data_key.to_string(),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// `ConfigInfoWrapper` data model.
pub struct ConfigInfoWrapper {
    /// The `id` value.
    pub id: Option<u64>,
    /// The `namespace_id` value.
    pub namespace_id: String,
    /// The `group_name` value.
    pub group_name: String,
    /// The `data_id` value.
    pub data_id: String,
    /// The `md5` value.
    pub md5: Option<String>,
    /// The configuration type (for example, `yaml`, `json`, or `properties`).
    pub r#type: String,
    /// The `app_name` value.
    pub app_name: String,
    /// The `create_time` value.
    pub create_time: i64,
    /// The `modify_time` value.
    pub modify_time: i64,
    /// The `desc` value.
    pub desc: String,
    /// The `configTags` value. Tag names live in a relation table and are not
    /// present on a bare `config_info` row, so this stays empty for that path.
    pub config_tags: String,
}

impl From<entity::config_info::Model> for ConfigInfoWrapper {
    fn from(value: entity::config_info::Model) -> Self {
        Self {
            id: Some(value.id as u64),
            namespace_id: value.tenant_id.unwrap_or_default(),
            group_name: value.group_id.unwrap_or_default(),
            data_id: value.data_id,
            md5: value.md5,
            r#type: value.r#type.unwrap_or_default(),
            app_name: value.app_name.unwrap_or_default(),
            create_time: value
                .gmt_create
                .map_or(0, |e| e.and_utc().timestamp_millis()),
            modify_time: value
                .gmt_modified
                .map_or(0, |e| e.and_utc().timestamp_millis()),
            desc: value.c_desc.unwrap_or_default(),
            config_tags: String::new(),
        }
    }
}

impl From<&entity::config_info::Model> for ConfigInfoWrapper {
    fn from(value: &entity::config_info::Model) -> Self {
        Self {
            id: Some(value.id as u64),
            namespace_id: value.tenant_id.clone().unwrap_or_default(),
            group_name: value.group_id.clone().unwrap_or_default(),
            data_id: value.data_id.to_string(),
            md5: value.md5.clone(),
            r#type: value.r#type.clone().unwrap_or_default(),
            app_name: value.app_name.clone().unwrap_or_default(),
            create_time: value
                .gmt_create
                .map_or(0, |e| e.and_utc().timestamp_millis()),
            modify_time: value
                .gmt_modified
                .map_or(0, |e| e.and_utc().timestamp_millis()),
            desc: value.c_desc.clone().unwrap_or_default(),
            config_tags: String::new(),
        }
    }
}

#[derive(Default)]
/// `ConfigType` enumeration.
pub enum ConfigType {
    /// Properties format.
    Properties,
    /// XML format.
    Xml,
    /// JSON format.
    Json,
    #[default]
    /// Plain text format.
    Text,
    /// HTML format.
    Html,
    /// YAML format.
    Yaml,
    /// TOML format.
    Toml,
    /// Not a real type; upstream `ConfigType.UNSET("unset")` is a valid value
    /// and is persisted verbatim (Nacos 3.3.1).
    Unset,
}

impl ConfigType {
    /// `as_str` operation.
    pub fn as_str(&self) -> &'static str {
        match self {
            ConfigType::Properties => "properties",
            ConfigType::Xml => "xml",
            ConfigType::Json => "json",
            ConfigType::Text => "text",
            ConfigType::Html => "html",
            ConfigType::Yaml => "yaml",
            ConfigType::Toml => "toml",
            ConfigType::Unset => "unset",
        }
    }
}

impl Display for ConfigType {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.as_str())
    }
}

impl FromStr for ConfigType {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "properties" => Ok(ConfigType::Properties),
            "xml" => Ok(ConfigType::Xml),
            "json" => Ok(ConfigType::Json),
            "text" => Ok(ConfigType::Text),
            "html" => Ok(ConfigType::Html),
            "yaml" => Ok(ConfigType::Yaml),
            "toml" => Ok(ConfigType::Toml),
            "unset" => Ok(ConfigType::Unset),
            _ => Err(format!("Invalid config type: {}", s)),
        }
    }
}

/// Basic config info for list queries
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigBasicInfo {
    /// The storage id; upstream emits it as a JSON string.
    #[serde(with = "batata_api::serde_ext::string_i64")]
    pub id: i64,
    /// The `namespace_id` value.
    pub namespace_id: String,
    /// The `group_name` value.
    pub group_name: String,
    /// The `data_id` value.
    pub data_id: String,
    /// The `md5` value.
    pub md5: String,
    /// The configuration type (for example, `yaml`, `json`, or `properties`).
    pub r#type: String,
    /// The `app_name` value.
    pub app_name: String,
    /// The `create_time` value.
    pub create_time: i64,
    /// The `modify_time` value.
    pub modify_time: i64,
    /// The `desc` value.
    #[serde(default)]
    pub desc: String,
    /// The `configTags` value.
    #[serde(default)]
    pub config_tags: String,
}

impl From<ConfigInfoWrapper> for ConfigBasicInfo {
    fn from(value: ConfigInfoWrapper) -> Self {
        Self {
            id: value.id.unwrap_or_default() as i64,
            namespace_id: value.namespace_id,
            group_name: value.group_name,
            data_id: value.data_id,
            md5: value.md5.unwrap_or_default(),
            r#type: value.r#type,
            app_name: value.app_name,
            create_time: value.create_time,
            modify_time: value.modify_time,
            desc: value.desc,
            config_tags: value.config_tags,
        }
    }
}

impl From<entity::config_info::Model> for ConfigBasicInfo {
    fn from(value: entity::config_info::Model) -> Self {
        ConfigInfoWrapper::from(value).into()
    }
}

/// Gray/beta configuration info
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigGrayInfo {
    /// The `id` value. Upstream v3 `ConfigGrayInfo` inherits the string id.
    #[serde(with = "batata_api::serde_ext::string_i64")]
    pub id: i64,
    /// The `data_id` value.
    pub data_id: String,
    /// The `group` value.
    pub group: String,
    /// The `content` value.
    pub content: String,
    /// The `md5` value.
    pub md5: String,
    /// The `tenant` value.
    pub tenant: String,
    /// The `gray_name` value.
    pub gray_name: String,
    /// The `gray_rule` value.
    pub gray_rule: String,
    /// The `src_user` value.
    pub src_user: String,
    /// The configuration type (for example, `yaml`, `json`, or `properties`).
    pub r#type: String,
}

impl From<entity::config_info_gray::Model> for ConfigGrayInfo {
    fn from(value: entity::config_info_gray::Model) -> Self {
        Self {
            id: value.id,
            data_id: value.data_id,
            group: value.group_id,
            content: value.content,
            md5: value.md5.unwrap_or_default(),
            tenant: value.tenant_id.unwrap_or_default(),
            gray_name: value.gray_name,
            gray_rule: value.gray_rule,
            src_user: value.src_user.unwrap_or_default(),
            r#type: String::new(),
        }
    }
}

impl From<ConfigInfoGrayWrapper> for ConfigGrayInfo {
    fn from(value: ConfigInfoGrayWrapper) -> Self {
        Self {
            id: value.config_info.config_info_base.id,
            data_id: value.config_info.config_info_base.data_id,
            group: value.config_info.config_info_base.group,
            content: value.config_info.config_info_base.content,
            md5: value.config_info.config_info_base.md5,
            tenant: value.config_info.tenant,
            gray_name: value.gray_name,
            gray_rule: value.gray_rule,
            src_user: value.src_user,
            r#type: value.config_info.r#type,
        }
    }
}

/// Basic history info for list queries
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigHistoryBasicInfo {
    /// The `id` value. Upstream v3 `ConfigHistoryBasicInfo` inherits the string id.
    #[serde(with = "batata_api::serde_ext::string_i64")]
    pub id: i64,
    /// The `data_id` value.
    pub data_id: String,
    /// The `group` value.
    pub group: String,
    /// The `tenant` value.
    pub tenant: String,
    /// The `op_type` value.
    pub op_type: String,
    /// The `publish_type` value.
    pub publish_type: String,
    /// The `gray_name` value.
    pub gray_name: String,
    /// The `src_user` value.
    pub src_user: String,
    /// The `src_ip` value.
    pub src_ip: String,
    /// The `created_time` value.
    pub created_time: i64,
    /// The `last_modified_time` value.
    pub last_modified_time: i64,
}

impl From<ConfigHistoryInfo> for ConfigHistoryBasicInfo {
    fn from(value: ConfigHistoryInfo) -> Self {
        Self {
            id: value.id,
            data_id: value.data_id,
            group: value.group,
            tenant: value.tenant,
            op_type: value.op_type,
            publish_type: value.publish_type,
            gray_name: value.gray_name,
            src_user: value.src_user,
            src_ip: value.src_ip,
            created_time: value.created_time,
            last_modified_time: value.last_modified_time,
        }
    }
}

impl From<entity::his_config_info::Model> for ConfigHistoryBasicInfo {
    fn from(value: entity::his_config_info::Model) -> Self {
        ConfigHistoryInfo::from(value).into()
    }
}

/// Detailed history info
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigHistoryDetailInfo {
    /// The `id` value. Upstream v3 `ConfigHistoryDetailInfo` inherits the string id.
    #[serde(with = "batata_api::serde_ext::string_i64")]
    pub id: i64,
    /// The `data_id` value.
    pub data_id: String,
    /// The `group` value.
    pub group: String,
    /// The `tenant` value.
    pub tenant: String,
    /// The `content` value.
    pub content: String,
    /// The `md5` value.
    pub md5: String,
    /// The `app_name` value.
    pub app_name: String,
    /// The `op_type` value.
    pub op_type: String,
    /// The `publish_type` value.
    pub publish_type: String,
    /// The `gray_name` value.
    pub gray_name: String,
    /// Extended information for the config.
    pub ext_info: String,
    /// Schema text from `ext_info["c_schema"]` (Nacos 3.3.1).
    #[serde(default, with = "batata_api::serde_ext::nullable_string")]
    pub schema: String,
    /// Optional message attached to this publish operation (Nacos 3.3.1),
    /// emitted as JSON null when absent to match Jackson default inclusion.
    #[serde(default)]
    pub change_message: Option<String>,
    /// The user who created the config.
    pub src_user: String,
    /// The source IP of the request.
    pub src_ip: String,
    /// The creation time in milliseconds.
    pub created_time: i64,
    /// The last modification time in milliseconds.
    pub last_modified_time: i64,
    /// The encrypted data key.
    pub encrypted_data_key: String,
}

impl From<ConfigHistoryInfo> for ConfigHistoryDetailInfo {
    fn from(value: ConfigHistoryInfo) -> Self {
        Self {
            id: value.id,
            data_id: value.data_id,
            group: value.group,
            tenant: value.tenant,
            content: value.content,
            md5: value.md5,
            app_name: value.app_name,
            op_type: value.op_type,
            publish_type: value.publish_type,
            gray_name: value.gray_name,
            ext_info: value.ext_info.clone(),
            schema: serde_json::from_str::<serde_json::Value>(&value.ext_info)
                .ok()
                .and_then(|json| {
                    json.get("c_schema")
                        .and_then(|schema| schema.as_str().map(str::to_string))
                })
                .unwrap_or_default(),
            change_message: change_message_from_ext_info(&value.ext_info),
            src_user: value.src_user,
            src_ip: value.src_ip,
            created_time: value.created_time,
            last_modified_time: value.last_modified_time,
            encrypted_data_key: value.encrypted_data_key,
        }
    }
}

impl From<entity::his_config_info::Model> for ConfigHistoryDetailInfo {
    fn from(value: entity::his_config_info::Model) -> Self {
        ConfigHistoryInfo::from(value).into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_basic_info_matches_upstream_wire_shape() {
        let info = ConfigBasicInfo {
            id: 9,
            desc: "d".to_string(),
            config_tags: "t1".to_string(),
            ..Default::default()
        };
        let json = serde_json::to_value(&info).unwrap();
        assert_eq!(json["id"], serde_json::json!("9"));
        assert_eq!(json["desc"], serde_json::json!("d"));
        assert_eq!(json["configTags"], serde_json::json!("t1"));

        let decoded: ConfigBasicInfo = serde_json::from_str(
            r#"{"id":9,"namespaceId":"","groupName":"","dataId":"","md5":"","type":"","appName":"","createTime":0,"modifyTime":0}"#,
        )
        .unwrap();
        assert_eq!(decoded.id, 9);
    }

    #[test]
    fn change_message_validation_matches_upstream_limits() {
        assert_eq!(normalize_change_message(None).unwrap(), None);
        assert_eq!(
            normalize_change_message(Some("   \n\t ".to_string())).unwrap(),
            None
        );
        assert_eq!(
            normalize_change_message(Some("rollback after incident".to_string())).unwrap(),
            Some("rollback after incident".to_string())
        );
        let too_long = "🙂".repeat(MAX_CHANGE_MESSAGE_CODE_POINTS + 1);
        assert!(normalize_change_message(Some(too_long)).is_err());
    }

    #[test]
    fn change_message_survives_ext_info_round_trip() {
        let mut ext = serde_json::json!({"desc": "kept", "type": "yaml"});
        with_change_message(&mut ext, Some("fix auth"));
        let stored = ext.to_string();
        assert_eq!(
            change_message_from_ext_info(&stored).as_deref(),
            Some("fix auth")
        );
        assert_eq!(ext["desc"], serde_json::json!("kept"));
        assert_eq!(ext["type"], serde_json::json!("yaml"));
        assert_eq!(change_message_from_ext_info("{}"), None);

        let mut ext = serde_json::json!({});
        with_change_message(&mut ext, Some("fix auth"));
        let detail = ConfigHistoryDetailInfo::from(ConfigHistoryInfo {
            ext_info: ext.to_string(),
            ..Default::default()
        });
        assert_eq!(detail.change_message.as_deref(), Some("fix auth"));
    }

    #[test]
    fn history_detail_schema_and_change_message_match_upstream_wire() {
        let detail = ConfigHistoryDetailInfo::from(ConfigHistoryInfo {
            ext_info: r#"{"c_schema":"v1","change_message":"fix auth"}"#.to_string(),
            ..Default::default()
        });
        assert_eq!(detail.schema, "v1");
        let wire = serde_json::to_value(&detail).unwrap();
        assert_eq!(wire["schema"], "v1");
        assert_eq!(wire["changeMessage"], "fix auth");

        let empty = ConfigHistoryDetailInfo::default();
        let wire = serde_json::to_value(&empty).unwrap();
        assert!(wire.get("schema").is_some_and(|v| v.is_null()));
        assert!(wire.get("changeMessage").is_some_and(|v| v.is_null()));
    }

    #[test]
    fn config_basic_info_from_wrapper_keeps_metadata() {
        let wrapper = ConfigInfoWrapper {
            id: Some(11),
            desc: "wrapper desc".to_string(),
            config_tags: "w1,w2".to_string(),
            ..Default::default()
        };
        let basic: ConfigBasicInfo = wrapper.into();
        assert_eq!(basic.id, 11);
        assert_eq!(basic.desc, "wrapper desc");
        assert_eq!(basic.config_tags, "w1,w2");
    }

    #[test]
    fn config_info_wrapper_reads_description_from_entity() {
        let stored = entity::config_info::Model {
            id: 11,
            data_id: "d.yaml".to_string(),
            group_id: Some("DEFAULT_GROUP".to_string()),
            content: Some("k: v".to_string()),
            md5: Some("md5".to_string()),
            gmt_create: None,
            gmt_modified: None,
            src_user: Some("tester".to_string()),
            src_ip: Some("127.0.0.1".to_string()),
            app_name: None,
            tenant_id: None,
            c_desc: Some("entity desc".to_string()),
            c_use: None,
            effect: None,
            r#type: Some("yaml".to_string()),
            c_schema: None,
            encrypted_data_key: None,
        };

        let wrapper = ConfigInfoWrapper::from(stored);
        assert_eq!(wrapper.id, Some(11));
        assert_eq!(wrapper.desc, "entity desc");
        assert!(
            wrapper.config_tags.is_empty(),
            "tag names live in a relation table, not the config_info row"
        );

        let basic: ConfigBasicInfo = wrapper.into();
        assert_eq!(basic.desc, "entity desc");
        assert!(basic.config_tags.is_empty());
    }

    #[test]
    fn test_config_form_default() {
        let form = ConfigForm::default();
        assert!(form.data_id.is_empty());
        assert!(form.group_name.is_empty());
        assert!(form.namespace_id.is_empty());
        assert!(form.content.is_empty());
        assert!(form.tag.is_none());
    }

    #[test]
    fn test_config_form_serialization() {
        let form = ConfigForm {
            data_id: "test-config".to_string(),
            group_name: "DEFAULT_GROUP".to_string(),
            namespace_id: "public".to_string(),
            content: "key=value".to_string(),
            r#type: "properties".to_string(),
            ..Default::default()
        };
        let json = serde_json::to_string(&form).unwrap();
        assert!(json.contains("dataId"));
        assert!(json.contains("groupName"));
    }

    #[test]
    fn test_config_request_info_default() {
        let info = ConfigRequestInfo::default();
        assert!(info.src_ip.is_empty());
        assert!(!info.update_for_exist);
    }

    #[test]
    fn test_config_info_base_default() {
        let base = ConfigInfoBase::default();
        assert_eq!(base.id, 0);
        assert!(base.data_id.is_empty());
        assert!(base.group.is_empty());
    }

    #[test]
    fn test_config_info_with_base() {
        let info = ConfigInfo {
            config_info_base: ConfigInfoBase {
                id: 1,
                data_id: "app.properties".to_string(),
                group: "DEFAULT_GROUP".to_string(),
                content: "server.port=8080".to_string(),
                md5: "abc123".to_string(),
                encrypted_data_key: String::new(),
            },
            tenant: "public".to_string(),
            app_name: "my-app".to_string(),
            r#type: "properties".to_string(),
        };
        assert_eq!(info.config_info_base.id, 1);
        assert_eq!(info.tenant, "public");
    }

    #[test]
    fn test_config_all_info_default() {
        let all_info = ConfigAllInfo::default();
        assert_eq!(all_info.create_time, 0);
        assert_eq!(all_info.modify_time, 0);
        assert!(all_info.create_user.is_empty());
    }

    #[test]
    fn test_config_type_default() {
        let ct = ConfigType::default();
        assert_eq!(ct.as_str(), "text");
    }

    #[test]
    fn test_config_type_as_str() {
        assert_eq!(ConfigType::Properties.as_str(), "properties");
        assert_eq!(ConfigType::Xml.as_str(), "xml");
        assert_eq!(ConfigType::Json.as_str(), "json");
        assert_eq!(ConfigType::Text.as_str(), "text");
        assert_eq!(ConfigType::Html.as_str(), "html");
        assert_eq!(ConfigType::Yaml.as_str(), "yaml");
        assert_eq!(ConfigType::Toml.as_str(), "toml");
        assert_eq!(ConfigType::Unset.as_str(), "unset");
    }

    #[test]
    fn test_config_type_unset_is_valid_upstream_type() {
        assert!(matches!(
            "unset".parse::<ConfigType>().unwrap(),
            ConfigType::Unset
        ));
        assert_eq!(ConfigType::from_str("unset").unwrap().as_str(), "unset");
        assert!(ConfigType::from_str("invalid").is_err());
    }

    #[test]
    fn test_config_type_display() {
        assert_eq!(format!("{}", ConfigType::Properties), "properties");
        assert_eq!(format!("{}", ConfigType::Json), "json");
        assert_eq!(format!("{}", ConfigType::Yaml), "yaml");
    }

    #[test]
    fn test_config_type_from_str() {
        assert!(matches!(
            "properties".parse::<ConfigType>().unwrap(),
            ConfigType::Properties
        ));
        assert!(matches!(
            "xml".parse::<ConfigType>().unwrap(),
            ConfigType::Xml
        ));
        assert!(matches!(
            "json".parse::<ConfigType>().unwrap(),
            ConfigType::Json
        ));
        assert!(matches!(
            "text".parse::<ConfigType>().unwrap(),
            ConfigType::Text
        ));
        assert!(matches!(
            "yaml".parse::<ConfigType>().unwrap(),
            ConfigType::Yaml
        ));
        assert!("invalid".parse::<ConfigType>().is_err());
    }

    #[test]
    fn test_config_form_deserialization() {
        let json = r#"{
            "dataId": "test.properties",
            "groupName": "DEFAULT_GROUP",
            "namespaceId": "public",
            "content": "key=value",
            "type": "properties"
        }"#;
        let form: ConfigForm = serde_json::from_str(json).unwrap();
        assert_eq!(form.data_id, "test.properties");
        assert_eq!(form.group_name, "DEFAULT_GROUP");
        assert_eq!(form.r#type, "properties");
    }

    /// Upstream `ConfigHistoryInfo.id` is annotated with
    /// `@JsonFormat(shape = STRING)`; batata must emit the same string shape
    /// and still accept the earlier numeric form.
    #[test]
    fn config_history_id_is_a_json_string() {
        let info = ConfigHistoryInfo {
            id: -3,
            ..Default::default()
        };
        let value = serde_json::to_value(&info).expect("serialize history");
        assert_eq!(value["id"], serde_json::json!("-3"));
        assert!(value["id"].is_string(), "id must be a JSON string");

        let round_trip: ConfigHistoryInfo =
            serde_json::from_value(value).expect("deserialize string id");
        assert_eq!(round_trip.id, -3);

        let mut numeric_id = serde_json::to_value(&info).unwrap();
        numeric_id["id"] = serde_json::json!(-3);
        let legacy: ConfigHistoryInfo =
            serde_json::from_value(numeric_id).expect("legacy numeric id");
        assert_eq!(legacy.id, -3);
    }

    #[test]
    fn config_info_base_id_is_a_json_string() {
        let base = ConfigInfoBase {
            id: 862_926_428_394_491_904,
            ..Default::default()
        };
        let value = serde_json::to_value(&base).expect("serialize config base");
        assert_eq!(value["id"], serde_json::json!("862926428394491904"));

        let legacy: ConfigInfoBase =
            serde_json::from_value(serde_json::json!({"id": 7, "dataId": "", "group": "", "content": "", "md5": "", "encryptedDataKey": ""}))
                .expect("legacy numeric id");
        assert_eq!(legacy.id, 7);
    }

    #[test]
    fn config_detail_and_history_ids_match_upstream_wire_shape() {
        let values = [
            serde_json::to_value(ConfigHistoryBasicInfo {
                id: 11,
                ..Default::default()
            })
            .unwrap(),
            serde_json::to_value(ConfigHistoryDetailInfo {
                id: 11,
                ..Default::default()
            })
            .unwrap(),
            serde_json::to_value(ConfigGrayInfo {
                id: 11,
                ..Default::default()
            })
            .unwrap(),
        ];
        for value in values {
            assert_eq!(value["id"], serde_json::json!("11"));
        }
    }

    /// Same characterization for the optional id: `Some` is a number and
    /// `None` is null, and a string is rejected rather than coerced.
    #[test]
    fn config_wrapper_id_is_a_json_number_or_null() {
        let some = ConfigInfoWrapper {
            id: Some(7),
            ..Default::default()
        };
        let value = serde_json::to_value(&some).expect("serialize wrapper");
        assert_eq!(value["id"], serde_json::json!(7));
        assert!(value["id"].is_number(), "Some(id) must stay numeric");

        let none = ConfigInfoWrapper {
            id: None,
            ..Default::default()
        };
        let none_value = serde_json::to_value(&none).expect("serialize wrapper");
        assert!(none_value["id"].is_null(), "None serializes to null");

        let decoded: ConfigInfoWrapper =
            serde_json::from_value(none_value).expect("deserialize null id");
        assert_eq!(decoded.id, None);

        let mut missing = serde_json::to_value(&some).unwrap();
        missing.as_object_mut().unwrap().remove("id");
        let decoded: ConfigInfoWrapper =
            serde_json::from_value(missing).expect("deserialize missing id");
        assert_eq!(decoded.id, None);

        let mut string_id = serde_json::to_value(&some).unwrap();
        string_id["id"] = serde_json::json!("7");
        assert!(
            serde_json::from_value::<ConfigInfoWrapper>(string_id).is_err(),
            "a string id must not decode into u64"
        );
    }
}
