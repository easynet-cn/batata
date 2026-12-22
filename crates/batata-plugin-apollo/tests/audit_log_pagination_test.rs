//! Regression tests for audit-log pagination tie-breaking.
//!
//! Upstream `d2f9ed44` sorts audit logs by `dataChangeCreatedTime DESC, id DESC`
//! so rows sharing a timestamp keep a stable order across pages. These tests
//! seed equal timestamps directly and assert that both batata persistence
//! backends paginate by descending id within a tie. The embedded suite always
//! runs; the SQL suite self-skips unless `TEST_DATABASE_URL` is set.

use std::sync::Arc;

use batata_consistency::raft::state_machine::{CF_APOLLO_AUDIT_LOG, RocksStateMachine};
use batata_plugin_apollo::entity::apollo_audit_log;
use batata_plugin_apollo::persistence::embedded::EmbeddedApolloPersistence;
use batata_plugin_apollo::persistence::embedded::JsonStore;
use batata_plugin_apollo::persistence::traits::AuditLogPersistence;
use sea_orm::entity::prelude::TimeDateTime;
use time::{Date, Month, Time};

/// A fixed, shared timestamp so every seeded row ties on time.
fn tied_time(hour: u8) -> TimeDateTime {
    TimeDateTime::new(
        Date::from_calendar_date(2026, Month::December, 5).expect("valid date"),
        Time::from_hms(hour, 0, 0).expect("valid time"),
    )
}

fn seeded_model(id: i64, op_name: &str) -> apollo_audit_log::Model {
    apollo_audit_log::Model {
        id,
        trace_id: format!("trace-{op_name}"),
        span_id: format!("span-{op_name}"),
        parent_span_id: None,
        follows_from_span_id: None,
        operator: "tester".to_string(),
        op_type: "default".to_string(),
        op_name: op_name.to_string(),
        description: None,
        is_deleted: false,
        deleted_at: 0,
        data_change_created_by: Some("tester".to_string()),
        data_change_created_time: tied_time(12),
        data_change_last_modified_by: "system".to_string(),
        data_change_last_time: tied_time(12),
    }
}

/// Seed `count` rows that all share `TIED_TIME` but carry distinct ids.
/// Insertion order is deliberately ascending so the generated ids and the
/// key order match, leaving the descending id sort as the only thing that
/// can produce the expected page order.
async fn seed_tied_rows(db: Arc<rocksdb::DB>, ids: &[i64]) {
    let store = JsonStore::new(db, CF_APOLLO_AUDIT_LOG);
    for &id in ids {
        let model = seeded_model(id, "Namespace.create");
        store
            .put(format!("id:{id}").as_bytes(), &model)
            .expect("seed audit log row");
    }
}

/// Set up an embedded persistence with an owned temp RocksDB and seed rows.
macro_rules! seeded_persistence {
    ($ids:expr) => {{
        let tmp = tempfile::tempdir().expect("create temp dir");
        let sm = RocksStateMachine::with_options_and_cfs(tmp.path(), None, None, &[])
            .await
            .expect("open RocksStateMachine");
        seed_tied_rows(sm.db(), $ids).await;
        // Keep the tempdir alive for the test duration.
        (EmbeddedApolloPersistence::new(sm.db()), tmp)
    }};
}

#[tokio::test]
async fn embedded_tied_timestamps_page_by_descending_id() {
    // 11 rows on one page boundary, mirroring upstream's pageSize + 1 case.
    let ids: Vec<i64> = (1..=11).collect();
    let (persistence, _tmp) = seeded_persistence!(&ids);

    // Persistence pages are 1-based (`page.max(1)`): page 1 holds ids
    // 11 down to 2, page 2 holds the remainder id 1.
    let (page1, total) = persistence
        .list_audit_logs(None, None, None, None, 1, 10)
        .await
        .expect("list page 1");
    assert_eq!(total, 11, "all seeded rows counted");
    let page1_ids: Vec<i64> = page1.iter().map(|m| m.id).collect();
    assert_eq!(page1_ids, vec![11, 10, 9, 8, 7, 6, 5, 4, 3, 2]);

    let (page2, total) = persistence
        .list_audit_logs(None, None, None, None, 2, 10)
        .await
        .expect("list page 2");
    assert_eq!(total, 11, "total stable across pages");
    let page2_ids: Vec<i64> = page2.iter().map(|m| m.id).collect();
    assert_eq!(page2_ids, vec![1], "remainder lands on page 2");
}

#[tokio::test]
async fn embedded_tied_timestamps_keep_time_precedence() {
    // A later timestamp must sort before older rows even with a lower id.
    let tmp = tempfile::tempdir().expect("create temp dir");
    let sm = RocksStateMachine::with_options_and_cfs(tmp.path(), None, None, &[])
        .await
        .expect("open RocksStateMachine");
    let store = JsonStore::new(sm.db(), CF_APOLLO_AUDIT_LOG);

    let older = seeded_model(9, "Namespace.create");
    let mut newer = seeded_model(1, "Namespace.create");
    newer.data_change_created_time = tied_time(13);
    newer.data_change_last_time = newer.data_change_created_time;
    store.put(b"id:9", &older).expect("seed older row");
    store.put(b"id:1", &newer).expect("seed newer row");

    let persistence = EmbeddedApolloPersistence::new(sm.db());
    let (page, total) = persistence
        .list_audit_logs(None, None, None, None, 1, 10)
        .await
        .expect("list all");
    assert_eq!(total, 2);
    let ids: Vec<i64> = page.iter().map(|m| m.id).collect();
    assert_eq!(ids, vec![1, 9], "time wins over id, id breaks ties");
}

#[tokio::test]
async fn embedded_single_tied_row_is_returned() {
    // Success path: a lone row with a tied timestamp is still returned.
    let (persistence, _tmp) = seeded_persistence!(&[42]);
    let (page, total) = persistence
        .list_audit_logs(None, None, None, None, 1, 10)
        .await
        .expect("list single row");
    assert_eq!(total, 1);
    assert_eq!(page.len(), 1);
    assert_eq!(page[0].id, 42);
}

/// SQL backend: same tie-break assertion, self-skipped without a live DB.
/// Seeds through SeaORM with explicit ids so the timestamp tie is exact even
/// though `create_audit_log` itself stamps `Utc::now()`.
#[tokio::test]
async fn sql_tied_timestamps_page_by_descending_id() {
    use batata_plugin_apollo::migration::ApolloMigrator;
    use batata_plugin_apollo::persistence::sql::SqlApolloPersistence;
    use sea_orm::ActiveModelTrait;
    use sea_orm_migration::MigratorTrait;

    let Ok(url) = std::env::var("TEST_DATABASE_URL") else {
        eprintln!("TEST_DATABASE_URL not set; skipping SQL audit pagination test");
        return;
    };
    let conn = match sea_orm::Database::connect(&url).await {
        Ok(c) => c,
        Err(e) => {
            eprintln!("SQL connect failed, skipping: {e}");
            return;
        }
    };
    if ApolloMigrator::up(&conn, None).await.is_err() {
        eprintln!("SQL migration failed, skipping");
        return;
    }

    // Seed rows that all share TIED_TIME with distinct ids, inserted in
    // ascending order so only the DESC id tie-break yields the expected page.
    let ids: Vec<i64> = (1..=11).collect();
    for id in &ids {
        let model = seeded_model(*id, "Namespace.create");
        let active: apollo_audit_log::ActiveModel = model.into();
        match active.insert(&conn).await {
            Ok(_) => {}
            Err(e) => {
                eprintln!("SQL seed failed, skipping: {e}");
                return;
            }
        }
    }

    let persistence = SqlApolloPersistence::new(conn);
    let (page1, total) = persistence
        .list_audit_logs(None, None, None, None, 1, 10)
        .await
        .expect("list SQL page 1");
    assert_eq!(total, 11, "all seeded SQL rows counted");
    let page1_ids: Vec<i64> = page1.iter().map(|m| m.id).collect();
    assert_eq!(page1_ids, vec![11, 10, 9, 8, 7, 6, 5, 4, 3, 2]);

    let (page2, total) = persistence
        .list_audit_logs(None, None, None, None, 2, 10)
        .await
        .expect("list SQL page 2");
    assert_eq!(total, 11, "SQL total stable across pages");
    let page2_ids: Vec<i64> = page2.iter().map(|m| m.id).collect();
    assert_eq!(page2_ids, vec![1], "SQL remainder lands on page 2");
}
