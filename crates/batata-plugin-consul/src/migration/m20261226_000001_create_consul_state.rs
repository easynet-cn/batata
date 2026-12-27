use sea_orm_migration::prelude::*;

/// Creates the shared byte-level Consul state table used when Consul runs in
/// `ExternalDb` standalone mode.
#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let backend = manager.get_database_backend();
        manager
            .create_table(
                Table::create()
                    .table(ConsulState::Table)
                    .if_not_exists()
                    .col(cf_column(ConsulState::Cf, backend))
                    .col(key_column(ConsulState::K, backend))
                    .col(value_column(ConsulState::V, backend))
                    .primary_key(Index::create().col(ConsulState::Cf).col(ConsulState::K))
                    .to_owned(),
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(Table::drop().table(ConsulState::Table).to_owned())
            .await
    }
}

fn cf_column<T: IntoIden>(col: T, _backend: sea_orm::DatabaseBackend) -> ColumnDef {
    let mut def = ColumnDef::new(col);
    def.string_len(64).not_null();
    def.take()
}

fn key_column<T: IntoIden>(col: T, backend: sea_orm::DatabaseBackend) -> ColumnDef {
    let mut def = ColumnDef::new(col);
    match backend {
        sea_orm::DatabaseBackend::MySql => {
            def.custom(Alias::new("VARBINARY(2048)")).not_null();
        }
        sea_orm::DatabaseBackend::Postgres => {
            def.custom(Alias::new("BYTEA")).not_null();
        }
        _ => {
            def.custom(Alias::new("BLOB")).not_null();
        }
    }
    def.take()
}

fn value_column<T: IntoIden>(col: T, backend: sea_orm::DatabaseBackend) -> ColumnDef {
    let mut def = ColumnDef::new(col);
    match backend {
        sea_orm::DatabaseBackend::MySql => {
            def.custom(Alias::new("LONGBLOB")).not_null();
        }
        sea_orm::DatabaseBackend::Postgres => {
            def.custom(Alias::new("BYTEA")).not_null();
        }
        _ => {
            def.custom(Alias::new("BLOB")).not_null();
        }
    }
    def.take()
}

#[derive(DeriveIden)]
enum ConsulState {
    Table,
    Cf,
    K,
    V,
}
