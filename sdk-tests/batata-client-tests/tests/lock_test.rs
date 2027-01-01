//! Distributed lock functional tests for `BatataLockService`.
//!
//! Covers the high-level acquire/release path and the upstream-compatible
//! `remote_try_lock` / `remote_release_lock` bypass methods.

mod common;

use batata_client::lock::BatataLockService;

fn unique_key(tag: &str) -> String {
    format!("rust-sdk-lock-{}-{}", tag, common::test_id())
}

#[tokio::test]
async fn test_lock_acquire_and_release_between_owners() {
    common::init_tracing();
    let grpc = common::create_config_grpc_client().await.unwrap();
    let owner_a = BatataLockService::new(grpc.clone());
    let owner_b = BatataLockService::new(grpc);
    let key = unique_key("basic");

    assert!(owner_a.try_lock(&key, 10_000).await.unwrap());
    assert!(
        !owner_b.try_lock(&key, 10_000).await.unwrap(),
        "A second owner must not acquire a held lock"
    );
    assert!(owner_a.unlock(&key).await.unwrap());
    assert!(owner_b.try_lock(&key, 10_000).await.unwrap());
    assert!(owner_b.unlock(&key).await.unwrap());

    owner_a.shutdown();
    owner_b.shutdown();
}

#[tokio::test]
async fn test_remote_try_lock_and_release_bypass_watchdog() {
    common::init_tracing();
    let grpc = common::create_config_grpc_client().await.unwrap();
    let lock = BatataLockService::new(grpc);
    let key = unique_key("remote");

    assert!(lock.remote_try_lock(&key, 10_000).await.unwrap());
    assert_eq!(
        lock.watchdog().registration_count(),
        0,
        "remote_try_lock must not register the local watchdog"
    );
    assert!(lock.remote_release_lock(&key).await.unwrap());
    assert!(lock.remote_try_lock(&key, 10_000).await.unwrap());
    assert!(lock.remote_release_lock(&key).await.unwrap());

    lock.shutdown();
}
