//! Stable numeric config IDs for RocksDB-backed config storage.
//!
//! Upstream Nacos `config_info.id` is a persistent numeric identity used by
//! `export2?ids=`, `DELETE /v3/admin/cs/config/batch?ids=`, `clone.cfgId`, and
//! history references. RocksDB keys configs by `tenant@@group@@data_id`, so
//! this module maintains a reversible, Raft-deterministic ID index in its own
//! column family:
//!
//! * `fwd:<tenant>@@<group>@@<data_id>` -> 8-byte big-endian `i64`
//! * `rev:<20-digit decimal id>`        -> `<tenant>@@<group>@@<data_id>`
//! * `seq`                              -> 8-byte big-endian last issued `i64`
//!
//! All ID mutations are appended to the caller's `WriteBatch`, so an ID is
//! never issued without its config and a config never loses its ID. Live
//! configs are the only forward-mapped entries; deleting a config removes
//! both its forward and reverse mapping, matching upstream's removal of the
//! `config_info` row (and preventing an old ID from resolving to a later
//! config re-created under the same natural key).

use anyhow::{anyhow, bail};
use rocksdb::{ColumnFamily, DB, WriteBatch};

use super::keys::config_key_bytes;

/// RocksDB column family holding the reversible numeric config ID index.
pub const CF_CONFIG_ID: &str = "batata_config_id";

const KEY_SEQ: &[u8] = b"seq";
const FWD_PREFIX: &[u8] = b"fwd:";
const REV_PREFIX: &[u8] = b"rev:";

/// Build the forward ID key from a `CF_CONFIG` key byte slice.
pub fn forward_key_from_config_key(config_key: &[u8]) -> Vec<u8> {
    let mut key = Vec::with_capacity(FWD_PREFIX.len() + config_key.len());
    key.extend_from_slice(FWD_PREFIX);
    key.extend_from_slice(config_key);
    key
}

/// Build the forward ID key from the natural config identity.
pub fn forward_key(data_id: &str, group: &str, tenant: &str) -> Vec<u8> {
    forward_key_from_config_key(config_key_bytes(data_id, group, tenant).as_bytes())
}

/// Build the reverse natural-key ID for a positive numeric config ID.
pub fn reverse_key(id: i64) -> [u8; 24] {
    let mut key = [0u8; 24];
    key[..REV_PREFIX.len()].copy_from_slice(REV_PREFIX);
    let digits = format!("{:020}", id);
    key[REV_PREFIX.len()..].copy_from_slice(digits.as_bytes());
    key
}

/// Encode a positive numeric ID as 8 big-endian bytes.
fn encode_id(id: i64) -> [u8; 8] {
    id.to_be_bytes()
}

/// Decode an 8-byte big-endian numeric ID, rejecting non-positive values.
pub fn decode_id(bytes: &[u8]) -> anyhow::Result<i64> {
    let raw: [u8; 8] = bytes
        .try_into()
        .map_err(|_| anyhow!("invalid config id length: {}", bytes.len()))?;
    let id = i64::from_be_bytes(raw);
    if id <= 0 {
        bail!("invalid non-positive config id: {}", id);
    }
    Ok(id)
}

/// Resolve the numeric ID of a live config, if one has been issued.
pub fn lookup_config_id(
    db: &DB,
    data_id: &str,
    group: &str,
    tenant: &str,
) -> anyhow::Result<Option<i64>> {
    lookup_config_id_by_config_key(db, config_key_bytes(data_id, group, tenant).as_bytes())
}

/// Resolve the numeric ID from a raw `CF_CONFIG` key (`tenant@@group@@data_id`).
pub fn lookup_config_id_by_config_key(db: &DB, config_key: &[u8]) -> anyhow::Result<Option<i64>> {
    let cf = cf_handle(db)?;
    db.get_cf(cf, forward_key_from_config_key(config_key))?
        .as_deref()
        .map(decode_id)
        .transpose()
}

/// Resolve the natural key `(data_id, group, tenant)` of a live config by ID.
pub fn lookup_config_key(db: &DB, id: i64) -> anyhow::Result<Option<(String, String, String)>> {
    if id <= 0 {
        return Ok(None);
    }
    let cf = cf_handle(db)?;
    let Some(bytes) = db.get_cf(cf, reverse_key(id))? else {
        return Ok(None);
    };
    let raw = std::str::from_utf8(&bytes)
        .map_err(|e| anyhow!("invalid config key for id {}: {}", id, e))?;
    let mut parts = raw.splitn(3, "@@");
    let tenant = parts.next().unwrap_or("");
    let group = parts.next().unwrap_or("");
    let data_id = parts.next().unwrap_or("");
    Ok(Some((
        data_id.to_string(),
        group.to_string(),
        tenant.to_string(),
    )))
}

/// Append the mutations that guarantee a stable numeric ID for this config.
///
/// Returns the ID that the config has (or will have after `batch` is written).
/// In distributed mode this runs inside deterministic Raft FSM apply; in
/// standalone mode the caller must serialize calls to this function with a
/// process-local mutex until the `WriteBatch` is committed so `seq` stays
/// collision-free.
pub fn ensure_config_id_ops(
    db: &DB,
    data_id: &str,
    group: &str,
    tenant: &str,
    batch: &mut WriteBatch,
) -> anyhow::Result<i64> {
    let cf = cf_handle(db)?;
    let fwd = forward_key(data_id, group, tenant);
    if let Some(existing) = db.get_cf(cf, &fwd)? {
        return decode_id(&existing);
    }
    let last = db
        .get_cf(cf, KEY_SEQ)?
        .as_deref()
        .map(decode_id)
        .transpose()?
        .unwrap_or(0);
    let next = last
        .checked_add(1)
        .ok_or_else(|| anyhow!("config id sequence overflow"))?;
    batch.put_cf(cf, KEY_SEQ, encode_id(next));
    batch.put_cf(cf, &fwd, encode_id(next));
    batch.put_cf(
        cf,
        reverse_key(next),
        config_key_bytes(data_id, group, tenant).as_bytes(),
    );
    Ok(next)
}

/// Remove both directions of the ID mapping when a config is deleted.
pub fn delete_config_id_ops(
    db: &DB,
    data_id: &str,
    group: &str,
    tenant: &str,
    batch: &mut WriteBatch,
) -> anyhow::Result<()> {
    let cf = cf_handle(db)?;
    let fwd = forward_key(data_id, group, tenant);
    let Some(bytes) = db.get_cf(cf, &fwd)? else {
        return Ok(());
    };
    let id = decode_id(&bytes)?;
    batch.delete_cf(cf, &fwd);
    batch.delete_cf(cf, reverse_key(id));
    Ok(())
}

fn cf_handle(db: &DB) -> anyhow::Result<&ColumnFamily> {
    db.cf_handle(CF_CONFIG_ID)
        .ok_or_else(|| anyhow!("Column family {} not found", CF_CONFIG_ID))
}

/// Backfill IDs for configs written before `CF_CONFIG_ID` existed.
///
/// Iterates `CF_CONFIG` in key order so replicas with pre-existing local data
/// assign identical IDs; snapshots already carry `CF_CONFIG_ID`, so a node
/// restored from a leader's snapshot needs no backfill.
pub fn backfill_config_ids(db: &DB) -> anyhow::Result<usize> {
    let cf_config = db
        .cf_handle(super::CF_CONFIG)
        .ok_or_else(|| anyhow!("Column family {} not found", super::CF_CONFIG))?;
    let cf_id = cf_handle(db)?;
    let mut batch = WriteBatch::default();
    let mut next = db
        .get_cf(cf_id, KEY_SEQ)?
        .as_deref()
        .map(decode_id)
        .transpose()?
        .unwrap_or(0);
    let mut backfilled = 0usize;

    for item in db.iterator_cf(cf_config, rocksdb::IteratorMode::Start) {
        let (key, _) = item.map_err(|e| anyhow!("RocksDB iterator error: {}", e))?;
        let fwd = forward_key_from_config_key(&key);
        if db.get_cf(cf_id, &fwd)?.is_some() {
            continue;
        }
        next = next
            .checked_add(1)
            .ok_or_else(|| anyhow!("config id sequence overflow"))?;
        batch.put_cf(cf_id, KEY_SEQ, encode_id(next));
        batch.put_cf(cf_id, &fwd, encode_id(next));
        batch.put_cf(cf_id, reverse_key(next), &key);
        backfilled += 1;
    }
    if backfilled > 0 {
        db.write(batch)?;
    }
    Ok(backfilled)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forward_and_reverse_keys_round_trip() {
        let fwd = forward_key("app.yaml", "DEFAULT_GROUP", "tenant-a");
        assert_eq!(fwd, b"fwd:tenant-a@@DEFAULT_GROUP@@app.yaml");
        let rev = reverse_key(42);
        assert_eq!(&rev, b"rev:00000000000000000042");
        assert_eq!(decode_id(&encode_id(42)).unwrap(), 42);
        assert!(decode_id(&encode_id(0)).is_err());
    }

    #[test]
    fn backfill_allocates_stable_ids_and_survives_restart() {
        let dir = tempfile::tempdir().unwrap();
        let mut open_opts = rocksdb::Options::default();
        open_opts.create_if_missing(true);
        open_opts.create_missing_column_families(true);
        let db = rocksdb::DB::open_cf_descriptors(
            &open_opts,
            dir.path(),
            [
                rocksdb::ColumnFamilyDescriptor::new(
                    super::super::CF_CONFIG,
                    rocksdb::Options::default(),
                ),
                rocksdb::ColumnFamilyDescriptor::new(CF_CONFIG_ID, rocksdb::Options::default()),
            ],
        )
        .unwrap();
        let cf = db.cf_handle(super::super::CF_CONFIG).unwrap();
        for key in ["t@@g@@b", "t@@g@@a"] {
            db.put_cf(cf, key.as_bytes(), b"value").unwrap();
        }
        assert_eq!(backfill_config_ids(&db).unwrap(), 2);
        assert_eq!(backfill_config_ids(&db).unwrap(), 0);
        let id_a = lookup_config_id(&db, "a", "g", "t").unwrap().unwrap();
        let id_b = lookup_config_id(&db, "b", "g", "t").unwrap().unwrap();
        assert_ne!(id_a, id_b);
        assert_eq!(
            lookup_config_key(&db, id_a).unwrap(),
            Some(("a".to_string(), "g".to_string(), "t".to_string()))
        );
        assert_eq!(lookup_config_key(&db, id_b + 1).unwrap(), None);
        drop(db);

        // Reopen: IDs must not be re-issued.
        let mut reopen_opts = rocksdb::Options::default();
        reopen_opts.create_if_missing(true);
        let db = rocksdb::DB::open_cf_descriptors(
            &reopen_opts,
            dir.path(),
            [
                rocksdb::ColumnFamilyDescriptor::new(
                    super::super::CF_CONFIG,
                    rocksdb::Options::default(),
                ),
                rocksdb::ColumnFamilyDescriptor::new(CF_CONFIG_ID, rocksdb::Options::default()),
            ],
        )
        .unwrap();
        assert_eq!(lookup_config_id(&db, "a", "g", "t").unwrap(), Some(id_a));
        assert_eq!(backfill_config_ids(&db).unwrap(), 0);
        let mut batch = WriteBatch::default();
        assert_eq!(
            ensure_config_id_ops(&db, "c", "g", "t", &mut batch).unwrap(),
            id_b + 1
        );
        assert_eq!(lookup_config_id(&db, "c", "g", "t").unwrap(), None);
        db.write(batch).unwrap();
        assert_eq!(
            lookup_config_id(&db, "c", "g", "t").unwrap(),
            Some(id_b + 1)
        );
        let mut delete_batch = WriteBatch::default();
        delete_config_id_ops(&db, "a", "g", "t", &mut delete_batch).unwrap();
        db.write(delete_batch).unwrap();
        assert_eq!(lookup_config_id(&db, "a", "g", "t").unwrap(), None);
        assert_eq!(lookup_config_key(&db, id_a).unwrap(), None);
    }
}
