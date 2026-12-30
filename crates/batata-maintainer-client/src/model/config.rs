//! Configuration management model types

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Basic configuration information.
///
/// Kept as an independent type even though it currently matches the
/// data-plane SDK field-for-field: maintainer and client model separate API
/// contracts that evolve independently, and both crates are published at
/// 1.0.0. `batata-console::convert_config_basic_info` performs the explicit
/// conversion instead of sharing a type identity.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigBasicInfo {
    /// Storage id; upstream sends it as a JSON string to avoid JS precision loss.
    #[serde(with = "batata_api::serde_ext::string_i64")]
    pub id: i64,
    /// The `namespace_id` field.
    pub namespace_id: String,
    /// The `group_name` field.
    pub group_name: String,
    /// The `data_id` field.
    pub data_id: String,
    /// The `md5` field (null on upstream history list rows).
    #[serde(default, with = "batata_api::serde_ext::nullable_string")]
    pub md5: String,
    /// The `type` field (null when unset upstream).
    #[serde(default, with = "batata_api::serde_ext::nullable_string")]
    pub r#type: String,
    /// The `app_name` field.
    pub app_name: String,
    /// The `create_time` field.
    pub create_time: i64,
    /// The `modify_time` field.
    pub modify_time: i64,
    /// The `desc` field.
    #[serde(default, with = "batata_api::serde_ext::nullable_string")]
    pub desc: String,
    /// The `configTags` field.
    #[serde(default, with = "batata_api::serde_ext::nullable_string")]
    pub config_tags: String,
}

/// Detailed configuration information
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigDetailInfo {
    #[serde(flatten)]
    /// The `config_basic_info` field.
    pub config_basic_info: ConfigBasicInfo,
    /// The `content` field.
    pub content: String,
    /// The `encrypted_data_key` field.
    #[serde(default, with = "batata_api::serde_ext::nullable_string")]
    pub encrypted_data_key: String,
    /// The `create_user` field.
    #[serde(default, with = "batata_api::serde_ext::nullable_string")]
    pub create_user: String,
    /// The `create_ip` field.
    #[serde(default, with = "batata_api::serde_ext::nullable_string")]
    pub create_ip: String,
    /// The `schema` field (upstream `ConfigDetailInfo#schema`, null when unset).
    #[serde(default, with = "batata_api::serde_ext::nullable_string")]
    pub schema: String,
}

/// Gray/beta configuration information
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigGrayInfo {
    /// The `config_detail_info` field.
    pub config_detail_info: ConfigDetailInfo,
    /// The `gray_name` field.
    pub gray_name: String,
    /// The `gray_rule` field.
    pub gray_rule: String,
}

/// Basic history information for config changes
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigHistoryBasicInfo {
    #[serde(flatten)]
    /// The `config_basic_info` field.
    pub config_basic_info: ConfigBasicInfo,
    /// The `src_ip` field (null when unset upstream).
    #[serde(default, with = "batata_api::serde_ext::nullable_string")]
    pub src_ip: String,
    /// The `src_user` field (null when unset upstream).
    #[serde(default, with = "batata_api::serde_ext::nullable_string")]
    pub src_user: String,
    /// The `op_type` field (null when unset upstream).
    #[serde(default, with = "batata_api::serde_ext::nullable_string")]
    pub op_type: String,
    /// The `publish_type` field (null when unset upstream).
    #[serde(default, with = "batata_api::serde_ext::nullable_string")]
    pub publish_type: String,
}

/// Detailed history information for config changes
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigHistoryDetailInfo {
    #[serde(flatten)]
    /// The `config_history_basic_info` field.
    pub config_history_basic_info: ConfigHistoryBasicInfo,
    /// The `content` field.
    #[serde(default, with = "batata_api::serde_ext::nullable_string")]
    pub content: String,
    /// The `encrypted_data_key` field.
    #[serde(default, with = "batata_api::serde_ext::nullable_string")]
    pub encrypted_data_key: String,
    /// The `gray_name` field.
    #[serde(default, with = "batata_api::serde_ext::nullable_string")]
    pub gray_name: String,
    /// The `ext_info` field.
    #[serde(default, with = "batata_api::serde_ext::nullable_string")]
    pub ext_info: String,
    /// Schema text from `ext_info["c_schema"]` (Nacos 3.3.1).
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    pub schema: String,
    /// Optional publish operation message (Nacos 3.3.1).
    #[serde(default)]
    pub change_message: Option<String>,
}

/// Configuration listener information
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigListenerInfo {
    /// The `query_type` field.
    pub query_type: String,
    /// The `listeners_status` field.
    pub listeners_status: HashMap<String, String>,
}

impl ConfigListenerInfo {
    /// The `QUERY_TYPE_CONFIG` constant.
    pub const QUERY_TYPE_CONFIG: &str = "config";
    /// The `QUERY_TYPE_IP` constant.
    pub const QUERY_TYPE_IP: &str = "ip";
}

/// Configuration clone information
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigCloneInfo {
    /// The `config_id` field.
    ///
    /// Upstream `ConfigCloneInfo.configId` is a Java `Long` fed from the
    /// string-shaped `ConfigBasicInfo.id`; Jackson accepts both wire shapes.
    #[serde(with = "batata_api::serde_ext::flex_i64")]
    pub config_id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `target_group_name` field.
    pub target_group_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `target_data_id` field.
    pub target_data_id: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_config_basic_info_serialization() {
        let info = ConfigBasicInfo {
            id: 1,
            namespace_id: "public".to_string(),
            group_name: "DEFAULT_GROUP".to_string(),
            data_id: "app.yaml".to_string(),
            md5: "abc123".to_string(),
            r#type: "yaml".to_string(),
            app_name: "test-app".to_string(),
            create_time: 1704067200000,
            modify_time: 1704067200000,
            desc: "test desc".to_string(),
            config_tags: "tag1,tag2".to_string(),
        };

        let json = serde_json::to_string(&info).unwrap();
        assert!(
            json.contains("\"id\":\"1\""),
            "upstream sends id as a string"
        );
        assert!(json.contains("\"namespaceId\":\"public\""));
        assert!(json.contains("\"groupName\":\"DEFAULT_GROUP\""));
        assert!(json.contains("\"dataId\":\"app.yaml\""));
        assert!(json.contains("\"desc\":\"test desc\""));
        assert!(json.contains("\"configTags\":\"tag1,tag2\""));

        let deserialized: ConfigBasicInfo = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.id, 1);
        assert_eq!(deserialized.data_id, "app.yaml");
        assert_eq!(deserialized.desc, "test desc");
        assert_eq!(deserialized.config_tags, "tag1,tag2");
    }

    #[test]
    fn test_config_basic_info_accepts_numeric_id() {
        let json = r#"{"id":42,"namespaceId":"public","groupName":"DEFAULT_GROUP","dataId":"app.yaml","md5":"x","type":"yaml","appName":"app","createTime":1,"modifyTime":2}"#;
        let info: ConfigBasicInfo = serde_json::from_str(json).unwrap();
        assert_eq!(info.id, 42);
        assert!(info.desc.is_empty());
        assert!(info.config_tags.is_empty());
    }

    #[test]
    fn test_config_detail_info_flatten() {
        let detail = ConfigDetailInfo {
            config_basic_info: ConfigBasicInfo {
                id: 1,
                data_id: "test.yaml".to_string(),
                desc: "test config".to_string(),
                config_tags: "tag1".to_string(),
                ..Default::default()
            },
            content: "key: value".to_string(),
            ..Default::default()
        };

        let json = serde_json::to_string(&detail).unwrap();
        // Flattened fields should appear exactly once: upstream detail inherits
        // desc/configTags from ConfigBasicInfo rather than redeclaring them.
        assert_eq!(json.matches("\"desc\":").count(), 1);
        assert_eq!(json.matches("\"configTags\":").count(), 1);
        assert!(json.contains("\"dataId\":\"test.yaml\""));
        assert!(json.contains("\"content\":\"key: value\""));

        let deserialized: ConfigDetailInfo = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.config_basic_info.data_id, "test.yaml");
        assert_eq!(deserialized.config_basic_info.desc, "test config");
        assert_eq!(deserialized.config_basic_info.config_tags, "tag1");
        assert_eq!(deserialized.content, "key: value");
    }

    #[test]
    fn test_config_gray_info_serialization() {
        let gray = ConfigGrayInfo {
            config_detail_info: ConfigDetailInfo::default(),
            gray_name: "beta".to_string(),
            gray_rule: r#"{"type":"tag","expr":"beta"}"#.to_string(),
        };

        let json = serde_json::to_string(&gray).unwrap();
        assert!(json.contains("\"grayName\":\"beta\""));

        let deserialized: ConfigGrayInfo = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.gray_name, "beta");
    }

    #[test]
    fn test_config_listener_info() {
        let mut listeners = HashMap::new();
        listeners.insert("192.168.1.1".to_string(), "abc123".to_string());

        let info = ConfigListenerInfo {
            query_type: ConfigListenerInfo::QUERY_TYPE_CONFIG.to_string(),
            listeners_status: listeners,
        };

        let json = serde_json::to_string(&info).unwrap();
        assert!(json.contains("\"queryType\":\"config\""));

        let deserialized: ConfigListenerInfo = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.query_type, "config");
        assert_eq!(deserialized.listeners_status.len(), 1);
    }

    #[test]
    fn config_clone_id_accepts_both_wire_shapes() {
        let from_string: ConfigCloneInfo =
            serde_json::from_str(r#"{"configId":"42","targetDataId":"b","targetGroupName":"g"}"#)
                .unwrap();
        let from_number: ConfigCloneInfo =
            serde_json::from_str(r#"{"configId":42,"targetDataId":"b","targetGroupName":"g"}"#)
                .unwrap();
        assert_eq!(from_string.config_id, 42);
        assert_eq!(from_number.config_id, 42);

        let json = serde_json::to_value(&from_string).unwrap();
        assert_eq!(json["configId"], serde_json::json!(42));
    }
}

#[cfg(test)]
mod upstream_null_field_contract_tests {
    use super::{
        ConfigBasicInfo, ConfigDetailInfo, ConfigHistoryBasicInfo, ConfigHistoryDetailInfo,
    };
    use crate::model::common::ApiResponse;
    use batata_client::Page;

    #[test]
    fn detail_info_accepts_upstream_null_fields() {
        let upstream = r#"{"id":"1111974386834874368","namespaceId":"public","groupName":"DEFAULT_GROUP","dataId":"app.yaml","md5":"abc","type":null,"appName":"","createTime":0,"modifyTime":1798544593307,"desc":null,"configTags":null,"content":"v1","encryptedDataKey":null,"createUser":null,"createIp":null,"schema":null}"#;
        let decoded: ConfigDetailInfo = serde_json::from_str(upstream)
            .expect("upstream detail JSON with nulls must deserialize");
        assert_eq!(decoded.content, "v1");
        assert_eq!(decoded.config_basic_info.r#type, "");
        assert_eq!(decoded.schema, "");

        let basic: ConfigBasicInfo = serde_json::from_str(upstream).unwrap();
        assert_eq!(basic.desc, "");
        assert_eq!(basic.app_name, "");
    }

    #[test]
    fn history_detail_accepts_upstream_null_fields() {
        let upstream = r#"{"id":"12","namespaceId":"public","groupName":"DEFAULT_GROUP","dataId":"app.yaml","md5":"abc","type":null,"appName":"","createTime":0,"modifyTime":1,"desc":null,"configTags":null,"srcIp":null,"srcUser":null,"opType":null,"publishType":null,"content":null,"encryptedDataKey":null,"grayName":null,"extInfo":null,"schema":null,"changeMessage":null}"#;
        let decoded: ConfigHistoryDetailInfo = serde_json::from_str(upstream)
            .expect("upstream history JSON with nulls must deserialize");
        assert_eq!(decoded.config_history_basic_info.src_ip, "");
        assert_eq!(decoded.config_history_basic_info.src_user, "");
        assert_eq!(decoded.config_history_basic_info.op_type, "");
        assert_eq!(decoded.config_history_basic_info.publish_type, "");
        assert_eq!(decoded.ext_info, "");
        assert_eq!(decoded.schema, "");
        assert!(decoded.change_message.is_none());
    }

    #[test]
    fn history_list_page_accepts_upstream_nulls() {
        let upstream = r#"{"code":0,"message":"success","data":{"totalCount":1,"pageNumber":1,"pagesAvailable":1,"pageItems":[{"id":"117870759423961865","namespaceId":"public","groupName":"DEFAULT_GROUP","dataId":"diag-hist.yaml","md5":"3872c9ae3f427af0be0ead09d07ae2cf","type":null,"appName":"","createTime":1798565054685,"modifyTime":1798565054685,"desc":null,"configTags":null,"srcIp":"127.0.0.1","srcUser":"nacos","opType":"I","publishType":"formal"}]}}"#;
        let decoded: ApiResponse<Page<ConfigHistoryBasicInfo>> =
            serde_json::from_str(upstream).expect("upstream history list must deserialize");
        assert_eq!(decoded.data.page_items.len(), 1);
        assert_eq!(
            decoded.data.page_items[0].config_basic_info.id,
            117870759423961865
        );
        assert_eq!(decoded.data.page_items[0].src_user, "nacos");
        assert_eq!(decoded.data.page_items[0].config_basic_info.r#type, "");
    }

    #[test]
    fn history_list_page_accepts_upstream_null_md5() {
        // Upstream ConfigRowMapperInjector.HISTORY_LIST_ROW_MAPPER does not
        // set md5, so Jackson emits `"md5": null` on history list rows.
        let upstream = r#"{"code":0,"message":"success","data":{"totalCount":1,"pageNumber":1,"pagesAvailable":1,"pageItems":[{"id":"196","namespaceId":"public","groupName":"DEFAULT_GROUP","dataId":"sdkdiff-curated-metadata","md5":null,"type":null,"appName":"","createTime":1272988800000,"modifyTime":1798585112411,"desc":null,"configTags":null,"srcIp":"203.0.113.9","srcUser":"sdkdiff-state-probe","opType":"I         ","publishType":"formal"}]}}"#;
        let decoded: ApiResponse<Page<ConfigHistoryBasicInfo>> = serde_json::from_str(upstream)
            .expect("upstream null-md5 history list must deserialize");
        assert_eq!(decoded.data.page_items[0].config_basic_info.md5, "");
        assert_eq!(decoded.data.page_items[0].op_type, "I         ");
    }
}
