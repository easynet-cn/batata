use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Eq, Serialize, Deserialize)]
#[sea_orm(table_name = "apollo_permission")]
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
    /// The `permission_type` field.
    #[serde(default, deserialize_with = "deserialize_permission_type")]
    pub permission_type: String,
    /// The `target_id` field.
    pub target_id: String,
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
/// SeaORM relation definitions for the `apollo_permission` entity.
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

/// Legacy RocksDB rows serialized `permission_type` as a numeric id before
/// the column was aligned to upstream's string enum. Accept both shapes so
/// existing embedded stores and Raft snapshots stay readable.
fn deserialize_permission_type<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(serde::Deserialize)]
    #[serde(untagged)]
    enum Raw {
        Name(String),
        LegacyId(i64),
    }
    match Raw::deserialize(deserializer)? {
        Raw::Name(name) => Ok(name),
        Raw::LegacyId(id) => legacy_name(id).map(str::to_string).ok_or_else(|| {
            serde::de::Error::custom(format!("unknown legacy permission_type {id}"))
        }),
    }
}

fn legacy_name(id: i64) -> Option<&'static str> {
    Some(match id {
        1 => "CreateApplication",
        2 => "ManageUsers",
        3 => "ManageAppMaster",
        4 => "CreateNamespace",
        5 => "CreateCluster",
        6 => "AssignRole",
        7 => "ModifyNamespace",
        8 => "ReleaseNamespace",
        9 => "ModifyNamespacesInCluster",
        10 => "ReleaseNamespacesInCluster",
        11 => "DeleteNamespace",
        12 => "DeleteCluster",
        13 => "DeleteApplication",
        14 => "CreateGrayRelease",
        15 => "MergeGrayRelease",
        16 => "DeleteGrayRelease",
        17 => "ManageConsumer",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::permission::permission_type;

    #[test]
    fn legacy_numeric_permission_type_deserializes_to_upstream_name() {
        let names = [
            ("CreateApplication", 1),
            ("ManageUsers", 2),
            ("ManageAppMaster", 3),
            ("CreateNamespace", 4),
            ("CreateCluster", 5),
            ("AssignRole", 6),
            ("ModifyNamespace", 7),
            ("ReleaseNamespace", 8),
            ("ModifyNamespacesInCluster", 9),
            ("ReleaseNamespacesInCluster", 10),
            ("DeleteNamespace", 11),
            ("DeleteCluster", 12),
            ("DeleteApplication", 13),
            ("CreateGrayRelease", 14),
            ("MergeGrayRelease", 15),
            ("DeleteGrayRelease", 16),
            ("ManageConsumer", 17),
        ];
        for (expected, id) in names {
            assert_eq!(legacy_name(id), Some(expected));
            let v: serde_json::Value =
                serde_json::from_str(&format!(r#"{{"permission_type":{id}}}"#)).unwrap();
            let decoded = deserialize_permission_type(v["permission_type"].clone()).unwrap();
            assert_eq!(decoded, expected);
        }
        assert_eq!(legacy_name(999), None);
        assert_eq!(permission_type::ASSIGN_ROLE, "AssignRole");
    }
}
