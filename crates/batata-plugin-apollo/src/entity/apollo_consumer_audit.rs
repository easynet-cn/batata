use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Eq, Serialize, Deserialize)]
#[sea_orm(table_name = "apollo_consumer_audit")]
/// Represents the `Model` entity.
pub struct Model {
    #[sea_orm(primary_key, auto_increment = true)]
    /// The `id` field.
    pub id: i64,
    /// The `consumer_id` field.
    /// The `consumer_id` field.
    #[serde(default)]
    pub consumer_id: Option<i64>,
    /// The `method` field.
    #[serde(default)]
    pub method: String,
    /// The `uri` field.
    #[serde(default)]
    pub uri: String,
    /// The `op_name` field.
    pub op_name: String,
    /// The `op_time` field.
    #[serde(with = "batata_common::datetime::naive_serde")]
    pub op_time: TimeDateTime,
    /// The `op_by` field.
    pub op_by: String,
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
/// SeaORM relation definitions for the `apollo_consumer_audit` entity.
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
