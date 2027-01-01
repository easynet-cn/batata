use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Eq, Serialize, Deserialize)]
#[sea_orm(table_name = "apollo_instance_config")]
/// Represents the `Model` entity.
pub struct Model {
    #[sea_orm(primary_key, auto_increment = true)]
    /// The `id` field.
    pub id: i64,
    #[serde(default)]
    /// The `instance_id` field.
    pub instance_id: Option<i64>,
    /// The `config_app_id` field.
    pub config_app_id: String,
    #[serde(alias = "cluster_name", default = "default_config_cluster_name")]
    /// The `config_cluster_name` field.
    pub config_cluster_name: String,
    #[serde(alias = "namespace_name", default = "default_config_namespace_name")]
    /// The `config_namespace_name` field.
    pub config_namespace_name: String,
    /// The `release_key` field.
    pub release_key: String,
    #[serde(default, with = "batata_common::datetime::naive_serde::option")]
    /// The `release_delivery_time` field.
    pub release_delivery_time: Option<TimeDateTime>,
    /// The `data_change_created_by` field.
    pub data_change_created_by: String,
    /// The `data_change_created_time` field.
    #[serde(with = "batata_common::datetime::naive_serde")]
    pub data_change_created_time: TimeDateTime,
    /// The `data_change_last_modified_by` field.
    pub data_change_last_modified_by: Option<String>,
    /// The `data_change_last_time` field. Legacy RocksDB rows allowed null,
    /// so fall back to a deterministic epoch when reading those rows.
    #[serde(
        default = "batata_common::datetime::default_naive",
        deserialize_with = "deserialize_instance_last_time"
    )]
    pub data_change_last_time: TimeDateTime,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
/// SeaORM relation definitions for the `apollo_instance_config` entity.
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

fn default_config_cluster_name() -> String {
    "default".to_string()
}

fn default_config_namespace_name() -> String {
    "default".to_string()
}

fn deserialize_instance_last_time<'de, D>(deserializer: D) -> Result<TimeDateTime, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let parsed = batata_common::datetime::naive_serde::option::deserialize(deserializer)?;
    Ok(parsed.unwrap_or_else(batata_common::datetime::default_naive))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_rocksdb_instance_config_row_still_deserializes() {
        let raw = r#"{
            "id": 1,
            "instance_id": 7,
            "config_app_id": "app-a",
            "cluster_name": "default",
            "namespace_name": "application",
            "configurations": "{}",
            "release_key": "",
            "data_change_created_by": "system",
            "data_change_created_time": "2026-01-01T00:00:00",
            "data_change_last_modified_by": null,
            "data_change_last_time": null
        }"#;
        let decoded: Model = serde_json::from_str(raw).unwrap();
        assert_eq!(decoded.instance_id, Some(7));
        assert_eq!(decoded.config_cluster_name, "default");
        assert_eq!(decoded.config_namespace_name, "application");
        assert_eq!(
            decoded.data_change_last_time,
            batata_common::datetime::default_naive()
        );
    }
}
