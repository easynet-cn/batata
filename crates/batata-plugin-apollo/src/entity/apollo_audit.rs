use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Eq, Serialize, Deserialize)]
#[sea_orm(table_name = "apollo_audit")]
/// Represents the `Model` entity.
pub struct Model {
    #[sea_orm(primary_key, auto_increment = true)]
    /// The `id` field.
    pub id: i64,
    /// The `is_deleted` field.
    #[serde(default)]
    pub is_deleted: bool,
    /// The `deleted_at` field.
    #[serde(default)]
    pub deleted_at: i64,
    /// The `audit_key` field.
    pub audit_key: String,
    /// The `entity_name` field.
    pub entity_name: String,
    /// The `entity_id` field. Legacy RocksDB rows serialized this as a
    /// `String`, so accept both shapes when reading existing stores.
    #[serde(default, deserialize_with = "deserialize_entity_id")]
    pub entity_id: Option<i64>,
    /// The `comment` field.
    #[serde(default)]
    pub comment: Option<String>,
    /// The `op_name` field.
    pub op_name: String,
    /// The `op_time` field.
    #[serde(with = "batata_common::datetime::naive_serde")]
    pub op_time: TimeDateTime,
    /// The `op_by` field.
    pub op_by: String,
    /// The `op_client_ip` field.
    pub op_client_ip: String,
    #[sea_orm(column_type = "custom(\"LONGTEXT\")")]
    /// The `detail` field.
    pub detail: Option<String>,
    /// The `data_change_created_by` field.
    pub data_change_created_by: String,
    /// The `data_change_created_time` field.
    #[serde(with = "batata_common::datetime::naive_serde")]
    pub data_change_created_time: TimeDateTime,
    /// The `data_change_last_modified_by` field.
    pub data_change_last_modified_by: Option<String>,
    /// The `data_change_last_time` field.
    #[serde(with = "batata_common::datetime::naive_serde::option")]
    pub data_change_last_time: Option<TimeDateTime>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
/// SeaORM relation definitions for the `apollo_audit` entity.
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

fn deserialize_entity_id<'de, D>(deserializer: D) -> Result<Option<i64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(serde::Deserialize)]
    #[serde(untagged)]
    enum Raw {
        Id(i64),
        Text(String),
        Null,
    }
    match Raw::deserialize(deserializer)? {
        Raw::Id(id) => Ok(Some(id)),
        Raw::Text(text) => Ok(text.parse::<i64>().ok()),
        Raw::Null => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_string_entity_id_deserializes() {
        #[derive(serde::Deserialize)]
        struct Holder {
            #[serde(deserialize_with = "deserialize_entity_id")]
            entity_id: Option<i64>,
        }
        let decoded: Holder = serde_json::from_str(r#"{"entity_id":"42"}"#).unwrap();
        assert_eq!(decoded.entity_id, Some(42));
        let numeric: Holder = serde_json::from_str(r#"{"entity_id":42}"#).unwrap();
        assert_eq!(numeric.entity_id, Some(42));
    }
}
