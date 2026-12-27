//! End-to-end tests for the Consul SQL store (`ExternalDb` standalone mode).
//!
//! These tests need a real MySQL or PostgreSQL database:
//! `TEST_DATABASE_URL="mysql://batata:batata@127.0.0.1:3307/batata_test" cargo test -p batata-plugin-consul --test consul_sql_store`
//! Without the variable they self-skip, matching the Apollo SQL suites.

use std::sync::Arc;

use batata_plugin::ProtocolAdapterPlugin;
use batata_plugin_consul::acl::AclToken;
use batata_plugin_consul::acl_store::AclStore;
use batata_plugin_consul::constants::{CF_CONSUL_KV, CF_CONSUL_SESSIONS};
use batata_plugin_consul::index_provider::{ConsulIndexProvider, ConsulTable};
use batata_plugin_consul::kv::{ConsulKVService, KVTxnOp, TxnOp, open_temp_consul_db};
use batata_plugin_consul::migration::run_consul_migrations_with_lock;
use batata_plugin_consul::model::{ConsulPluginConfig, SessionCreateRequest};
use batata_plugin_consul::plugin::ConsulPlugin;
use batata_plugin_consul::session::ConsulSessionService;
use batata_plugin_consul::store::ConsulStore;
use batata_plugin_consul::store::rocks::RocksStore;
use batata_plugin_consul::store::sql::SqlConsulStore;
use sea_orm::{ConnectionTrait, Database, DatabaseConnection, Statement};

async fn connect_and_reset() -> Option<DatabaseConnection> {
    let url = std::env::var("TEST_DATABASE_URL").ok()?;
    let db = Database::connect(&url)
        .await
        .expect("connect TEST_DATABASE_URL");
    run_consul_migrations_with_lock(&db)
        .await
        .expect("run Consul migrations");
    db.execute_raw(Statement::from_string(
        db.get_database_backend(),
        "DELETE FROM consul_state",
    ))
    .await
    .expect("reset consul_state");
    Some(db)
}

fn base64_value(value: &str) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(value.as_bytes())
}

#[tokio::test]
async fn sql_store_end_to_end() {
    let Some(db) = connect_and_reset().await else {
        eprintln!("TEST_DATABASE_URL not set; skipping Consul SQL store test");
        return;
    };

    let store: Arc<dyn ConsulStore> = Arc::new(
        SqlConsulStore::new(db.clone())
            .await
            .expect("build SQL Consul store"),
    );

    // Basic KV CRUD, prefix ordering and metadata round-trip.
    let (placeholder_db, _dir) = open_temp_consul_db();
    let kv = ConsulKVService::with_rocks(placeholder_db.clone()).with_store(store.clone());
    let put_a = kv.try_put("a".to_string(), "value-a", None).await.unwrap();
    kv.try_put("ab".to_string(), "value-ab", None)
        .await
        .unwrap();
    kv.try_put("b".to_string(), "value-b", None).await.unwrap();

    let fetched = kv.get("a").await.expect("key a must exist in SQL");
    assert_eq!(fetched.value.as_deref(), put_a.value.as_deref());
    assert_eq!(fetched.modify_index, put_a.modify_index);

    let keys: Vec<String> = kv
        .get_prefix("a")
        .await
        .into_iter()
        .map(|p| p.key)
        .collect();
    assert_eq!(keys, vec!["a".to_string(), "ab".to_string()]);

    // CAS: stale index fails, current index succeeds.
    assert!(
        !kv.try_cas("a".to_string(), "stale", put_a.modify_index + 100, None)
            .await
            .unwrap()
    );
    assert!(
        kv.try_cas("a".to_string(), "updated", put_a.modify_index, None)
            .await
            .unwrap()
    );

    // Transaction: a failing check rolls back the whole batch.
    let failing = vec![
        TxnOp {
            kv: Some(KVTxnOp {
                verb: "set".into(),
                key: "txn-should-not-exist".into(),
                value: Some(base64_value("x")),
                flags: None,
                index: None,
                session: None,
            }),
            ..Default::default()
        },
        TxnOp {
            kv: Some(KVTxnOp {
                verb: "check-not-exists".into(),
                key: "a".into(),
                value: None,
                flags: None,
                index: None,
                session: None,
            }),
            ..Default::default()
        },
    ];
    let result = kv.transaction(failing).await;
    assert!(result.errors.is_some(), "conflicting txn must fail");
    assert!(kv.get("txn-should-not-exist").await.is_none());
    assert!(
        store
            .get(CF_CONSUL_KV, b"txn-should-not-exist")
            .await
            .unwrap()
            .is_none(),
        "rolled-back txn must not reach SQL"
    );

    // Session lock acquire + destroy (default behavior=release).
    let session = ConsulSessionService::with_store(placeholder_db.clone(), store.clone());
    let created = session
        .create_session(SessionCreateRequest::default())
        .await;
    assert!(session.get_session(&created.id).await.is_some());
    assert!(
        kv.try_put_and_acquire("lock/key", "holder", None, &created.id)
            .await
            .unwrap()
    );
    assert!(session.destroy_session(&created.id).await);
    let released = kv.get("lock/key").await.expect("release keeps the key");
    assert!(released.session.is_none());

    // Behavior=delete removes the locked key on session destroy.
    let delete_req = SessionCreateRequest {
        behavior: Some("delete".into()),
        ..Default::default()
    };
    let delete_session = session.create_session(delete_req).await;
    assert!(
        kv.try_put_and_acquire("lock/delete", "holder", None, &delete_session.id)
            .await
            .unwrap()
    );
    assert!(session.destroy_session(&delete_session.id).await);
    assert!(kv.get("lock/delete").await.is_none());

    // Prefix delete removes KV rows and their session index entries.
    kv.try_put("prefix/1".into(), "1", None).await.unwrap();
    kv.try_put("prefix/2".into(), "2", None).await.unwrap();
    assert_eq!(kv.try_delete_prefix("prefix/").await.unwrap(), 2);
    assert!(kv.get_prefix("prefix/").await.is_empty());
    assert!(
        store
            .scan(CF_CONSUL_SESSIONS, b"kidx:")
            .await
            .unwrap()
            .iter()
            .all(|(k, _)| !String::from_utf8_lossy(k).contains("prefix/"))
    );

    // ACL persistence goes through the same store.
    let acl = AclStore::persistent_store(store.clone());
    let token = AclToken {
        accessor_id: "accessor-sql".into(),
        secret_id: Some("secret-sql".into()),
        ..Default::default()
    };
    acl.put_token("secret-sql", &token).await;
    assert!(acl.get_token("secret-sql").await.is_some());
    assert_eq!(
        acl.find_token_by_accessor("accessor-sql")
            .await
            .map(|(id, _)| id),
        Some("secret-sql".to_string())
    );

    // Key length limit fails closed.
    let oversized = vec![b'k'; 2049];
    let err = store
        .put(CF_CONSUL_KV, &oversized, b"{}")
        .await
        .expect_err("oversized keys must be rejected");
    assert!(err.contains("exceeds SQL limit"), "unexpected error: {err}");

    // 512 KiB value round-trips through the SQL blob column.
    let big_value = vec![b'v'; 512 * 1024];
    let big_base64 = {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(&big_value)
    };
    kv.try_put_base64("big/value".into(), Some(big_base64), None)
        .await
        .unwrap();
    assert_eq!(
        kv.get("big/value")
            .await
            .and_then(|p| p.raw_value())
            .map(|v| v.len()),
        Some(512 * 1024)
    );

    // Index provider persistence + restore (tables and KV tombstones).
    let provider = ConsulIndexProvider::new();
    provider.attach_store(store.clone()).await.unwrap();
    let persisted_kvs = provider.increment(ConsulTable::KVS);
    provider.record_kv_tombstone("deleted/key", persisted_kvs);
    // Allow the async SQL index sink to drain before checking SQL rows.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert!(
        store
            .get(
                batata_plugin_consul::constants::CF_CONSUL_INDEXES,
                ConsulTable::KVS.index_key().as_bytes()
            )
            .await
            .unwrap()
            .is_some(),
        "table index must be persisted in SQL"
    );

    // RocksDB / SQL parity for raw conditional operations, transactions and
    // the session-destroy cascade.
    let (rocks_db, _rocks_dir) = open_temp_consul_db();
    let rocks_store = RocksStore::new(rocks_db);
    let stores: [&dyn ConsulStore; 2] = [&rocks_store, store.as_ref()];
    for s in stores {
        let first = br#"{"pair":{"Key":"parity/k","CreateIndex":10,"ModifyIndex":10,"LockIndex":0,"Flags":0},"created_at":0,"modified_at":0}"#;
        let second = br#"{"pair":{"Key":"parity/k","CreateIndex":10,"ModifyIndex":11,"LockIndex":0,"Flags":0},"created_at":0,"modified_at":0}"#;
        s.put(CF_CONSUL_KV, b"parity/k", first).await.unwrap();
        assert_eq!(
            s.get(CF_CONSUL_KV, b"parity/k").await.unwrap().as_deref(),
            Some(&first[..])
        );
        assert!(
            s.kv_put_conditional("parity/k", Some(10), second, None)
                .await
                .unwrap()
        );
        assert!(
            !s.kv_put_conditional("parity/k", Some(10), first, None)
                .await
                .unwrap()
        );
        assert_eq!(
            s.get(CF_CONSUL_KV, b"parity/k").await.unwrap().as_deref(),
            Some(&second[..])
        );
        assert!(!s.kv_delete_conditional("parity/k", 10, None).await.unwrap());
        assert!(s.kv_delete_conditional("parity/k", 11, None).await.unwrap());
        assert!(s.get(CF_CONSUL_KV, b"parity/k").await.unwrap().is_none());

        let txn = vec![TxnOp {
            kv: Some(KVTxnOp {
                verb: "set".into(),
                key: "parity/tx".into(),
                value: Some(base64_value("txv")),
                flags: None,
                index: None,
                session: None,
            }),
            ..Default::default()
        }];
        let ok = s.kv_transaction(&txn, 20).await.unwrap();
        assert!(ok.errors.is_none());
        assert!(s.get(CF_CONSUL_KV, b"parity/tx").await.unwrap().is_some());

        let session = br#"{"session":{"Behavior":"delete"},"created_at_unix":0,"ttl_secs":0,"last_renewed_unix":0}"#;
        let locked = br#"{"pair":{"Key":"parity/lock","CreateIndex":21,"ModifyIndex":21,"LockIndex":1,"Flags":0,"Value":"dg==","Session":"sess-parity"},"created_at":0,"modified_at":0}"#;
        s.put(CF_CONSUL_SESSIONS, b"sess-parity", session)
            .await
            .unwrap();
        s.put(CF_CONSUL_KV, b"parity/lock", locked).await.unwrap();
        s.put(CF_CONSUL_SESSIONS, b"kidx:sess-parity:parity/lock", b"")
            .await
            .unwrap();
        let response = s.session_destroy("sess-parity", 30).await.unwrap();
        assert!(response.success);
        assert!(
            s.get(CF_CONSUL_SESSIONS, b"sess-parity")
                .await
                .unwrap()
                .is_none()
        );
        assert!(s.get(CF_CONSUL_KV, b"parity/lock").await.unwrap().is_none());
        assert!(
            s.get(CF_CONSUL_SESSIONS, b"kidx:sess-parity:parity/lock")
                .await
                .unwrap()
                .is_none()
        );
    }
    drop(provider);

    // Persistence across a fresh store: SQL is the single source of truth.
    drop(kv);
    drop(session);
    drop(acl);
    drop(store);
    drop(placeholder_db);

    let reopened: Arc<dyn ConsulStore> = Arc::new(
        SqlConsulStore::new(db.clone())
            .await
            .expect("reopen SQL store"),
    );
    let (placeholder_db2, _dir2) = open_temp_consul_db();
    let kv2 = ConsulKVService::with_rocks(placeholder_db2.clone()).with_store(reopened.clone());
    let persisted = kv2.get("a").await.expect("key a must survive reopen");
    assert_eq!(
        persisted.value.as_deref(),
        Some(base64_value("updated").as_str())
    );
    assert!(kv2.get("ab").await.is_some());
    assert!(kv2.get("b").await.is_some());
    let acl2 = AclStore::persistent_store(reopened.clone());
    assert!(acl2.get_token("secret-sql").await.is_some());
    let persisted_session =
        ConsulSessionService::with_store(placeholder_db2.clone(), reopened.clone());
    assert!(persisted_session.get_session(&created.id).await.is_none());

    let restored = ConsulIndexProvider::new();
    restored.attach_store(reopened.clone()).await.unwrap();
    assert!(restored.current_index(ConsulTable::KVS) >= persisted_kvs);
    assert!(restored.kv_graveyard_max_index("deleted/key") >= persisted_kvs);

    // Full plugin init in ExternalDb standalone mode runs migrations and wires
    // the SQL store into KV/session/ACL/index services.
    drop(kv2);
    drop(acl2);
    drop(persisted_session);
    drop(restored);
    drop(reopened);
    drop(placeholder_db2);

    let plugin = ConsulPlugin::from_plugin_config(ConsulPluginConfig {
        enabled: true,
        ..ConsulPluginConfig::default()
    });
    let mut ctx = batata_plugin::PluginContext::new();
    ctx.insert(batata_plugin::context_keys::IS_CLUSTER, Arc::new(false));
    ctx.insert(
        batata_plugin::context_keys::STORAGE_MODE,
        Arc::new(batata_persistence::model::StorageMode::ExternalDb),
    );
    ctx.insert(batata_plugin::context_keys::DATABASE, Arc::new(db.clone()));
    plugin.init(&ctx).await.expect("plugin init with SQL store");
    plugin
        .kv()
        .try_put("plugin/sql-key".into(), "plugin-ok", None)
        .await
        .unwrap();
    assert!(plugin.kv().get("plugin/sql-key").await.is_some());
    let row = db
        .query_one_raw(Statement::from_sql_and_values(
            db.get_database_backend(),
            match db.get_database_backend() {
                sea_orm::DatabaseBackend::Postgres => {
                    "SELECT k FROM consul_state WHERE cf = $1 AND k = $2"
                }
                _ => "SELECT k FROM consul_state WHERE cf = ? AND k = ?",
            },
            [
                sea_orm::Value::from(CF_CONSUL_KV),
                sea_orm::Value::from(&b"plugin/sql-key"[..]),
            ],
        ))
        .await
        .unwrap();
    assert!(row.is_some(), "plugin write must land in SQL");
}
