//! Database migrations for the Consul plugin (`ExternalDb` storage mode).

use sea_orm::{DatabaseBackend, Statement};
use sea_orm_migration::{MigratorTrait, prelude::*};
use sea_query::{Alias, Expr, Query, SelectStatement};

mod m20261226_000001_create_consul_state;

/// Migrator for Consul's shared state table.
///
/// Uses its own migration table so its schema history stays independent from
/// the core server migrations and from other plugins (mirroring Apollo).
pub struct ConsulMigrator;

#[async_trait::async_trait]
impl MigratorTrait for ConsulMigrator {
    fn migration_table_name() -> DynIden {
        SeaRc::new(Alias::new("seaql_migrations_consul"))
    }

    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![Box::new(m20261226_000001_create_consul_state::Migration)]
    }
}

const CONSUL_MIGRATION_LOCK_NAME: &str = "consul_migration";
const CONSUL_MIGRATION_LOCK_KEY: i64 = 0x636f_6e73_756c_4d49u64 as i64;

/// Upper bound on how long a node waits for a peer to finish migrating.
const CONSUL_MIGRATION_LOCK_DEADLINE: std::time::Duration = std::time::Duration::from_secs(60);
/// Backoff between two lock attempts.
const CONSUL_MIGRATION_LOCK_RETRY: std::time::Duration = std::time::Duration::from_millis(200);

/// Apply Consul migrations under a try-lock so concurrent startups sharing one
/// database serialize their DDL.
///
/// Mirrors [`crate::migration`] in the Apollo plugin: acquisition is a
/// bounded non-blocking try (`GET_LOCK(..., 0)` / `pg_try_advisory_lock`) and
/// pending migrations are re-checked while waiting so a node whose peer has
/// already finished returns without touching DDL.
pub async fn run_consul_migrations_with_lock(
    db: &sea_orm::DatabaseConnection,
) -> Result<(), sea_orm::DbErr> {
    let backend = db.get_database_backend();

    if pending_count(db).await? == 0 {
        return Ok(());
    }

    tracing::info!("Running Consul database migrations (acquiring advisory lock)...");

    let deadline = std::time::Instant::now() + CONSUL_MIGRATION_LOCK_DEADLINE;
    loop {
        if pending_count(db).await? == 0 {
            tracing::info!("Consul database migrations already applied by a peer node");
            return Ok(());
        }

        match try_acquire_migration_lock(db, backend).await {
            Ok(true) => {
                let result = if pending_count(db).await? == 0 {
                    Ok(())
                } else {
                    ConsulMigrator::up(db, None).await
                };
                if let Err(e) = release_migration_lock(db, backend).await {
                    tracing::warn!("Failed to release Consul migration advisory lock: {}", e);
                }
                result?;
                tracing::info!("Consul database migrations completed successfully");
                return Ok(());
            }
            Ok(false) => {}
            Err(e) => {
                tracing::warn!("Failed to acquire Consul migration advisory lock: {}", e);
            }
        }

        if std::time::Instant::now() >= deadline {
            return Err(sea_orm::DbErr::Custom(format!(
                "Timed out after {}s waiting for the Consul migration lock",
                CONSUL_MIGRATION_LOCK_DEADLINE.as_secs()
            )));
        }
        tokio::time::sleep(CONSUL_MIGRATION_LOCK_RETRY).await;
    }
}

async fn pending_count(db: &sea_orm::DatabaseConnection) -> Result<usize, sea_orm::DbErr> {
    Ok(ConsulMigrator::get_pending_migrations_read_only(db)
        .await?
        .len())
}

async fn try_acquire_migration_lock(
    db: &sea_orm::DatabaseConnection,
    backend: DatabaseBackend,
) -> Result<bool, sea_orm::DbErr> {
    match backend {
        DatabaseBackend::MySql => {
            let stmt = lock_select(&format!("GET_LOCK('{}', 0)", CONSUL_MIGRATION_LOCK_NAME));
            read_bool(db, &stmt, backend).await
        }
        DatabaseBackend::Postgres => {
            let stmt = lock_select(&format!(
                "pg_try_advisory_lock({})",
                CONSUL_MIGRATION_LOCK_KEY
            ));
            read_bool(db, &stmt, backend).await
        }
        DatabaseBackend::Sqlite => Ok(true),
        _ => Ok(true),
    }
}

fn lock_select(expr: &str) -> SelectStatement {
    Query::select()
        .expr_as(Expr::cust(expr.to_string()), Alias::new("locked"))
        .take()
}

async fn read_bool(
    db: &sea_orm::DatabaseConnection,
    stmt: &SelectStatement,
    backend: DatabaseBackend,
) -> Result<bool, sea_orm::DbErr> {
    let row = match db.query_one(stmt).await? {
        Some(row) => row,
        None => return Ok(false),
    };
    match backend {
        DatabaseBackend::MySql => {
            let value: Option<i32> = row.try_get("", "locked")?;
            Ok(value == Some(1))
        }
        _ => {
            let value: Option<bool> = row.try_get("", "locked")?;
            Ok(value.unwrap_or(false))
        }
    }
}

async fn release_migration_lock(
    db: &sea_orm::DatabaseConnection,
    backend: DatabaseBackend,
) -> Result<(), sea_orm::DbErr> {
    match backend {
        DatabaseBackend::MySql => {
            db.execute_raw(Statement::from_string(
                backend,
                format!("SELECT RELEASE_LOCK('{}')", CONSUL_MIGRATION_LOCK_NAME),
            ))
            .await?;
        }
        DatabaseBackend::Postgres => {
            db.execute_raw(Statement::from_string(
                backend,
                format!("SELECT pg_advisory_unlock({})", CONSUL_MIGRATION_LOCK_KEY),
            ))
            .await?;
        }
        _ => {}
    }
    Ok(())
}
