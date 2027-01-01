use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Eq, Serialize, Deserialize)]
#[sea_orm(table_name = "apollo_consumer_token")]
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
    /// The `consumer_id` field.
    pub consumer_id: i64,
    /// The `token` field.
    pub token: String,
    /// The `expires` field.
    #[serde(default, with = "batata_common::datetime::naive_serde::option")]
    pub expires: Option<TimeDateTime>,
    /// The `rate_limit` field.
    #[serde(default)]
    pub rate_limit: i32,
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
/// SeaORM relation definitions for the `apollo_consumer_token` entity.
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
