use sea_orm_migration::prelude::*;

use crate::migration::column_helper::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let backend = manager.get_database_backend();

        manager
            .create_table(
                Table::create()
                    .table(ApolloReleaseMessage::Table)
                    .if_not_exists()
                    .col(
                        unsigned_int(ApolloReleaseMessage::Id, backend)
                            .auto_increment()
                            .primary_key(),
                    )
                    .col(string_len_default(ApolloReleaseMessage::Message, 1024, ""))
                    .col(date_time(ApolloReleaseMessage::DataChangeLastTime))
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .name("idx_apollo_release_message_datachangelasttime")
                    .table(ApolloReleaseMessage::Table)
                    .col(ApolloReleaseMessage::DataChangeLastTime)
                    .if_not_exists()
                    .to_owned(),
            )
            .await?;

        // Upstream `ReleaseMessage` indexes `Message(191)` to stay inside the
        // MySQL 3072-byte key limit on varchar(1024); PG/SQLite use the full column.
        match backend {
            sea_orm::DatabaseBackend::MySql => {
                manager.get_connection().execute_unprepared(
                    "CREATE INDEX idx_apollo_release_message_message ON apollo_release_message (message(191))"
                ).await?;
            }
            _ => {
                manager
                    .create_index(
                        Index::create()
                            .name("idx_apollo_release_message_message")
                            .table(ApolloReleaseMessage::Table)
                            .col(ApolloReleaseMessage::Message)
                            .if_not_exists()
                            .to_owned(),
                    )
                    .await?;
            }
        }

        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(Table::drop().table(ApolloReleaseMessage::Table).to_owned())
            .await
    }
}

#[derive(DeriveIden)]
enum ApolloReleaseMessage {
    Table,
    Id,
    Message,
    DataChangeLastTime,
}
