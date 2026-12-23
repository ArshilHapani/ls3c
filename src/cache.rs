//! Optional embedded metadata cache.
//!
//! The cache sits behind the [`CacheStore`] storage-adapter trait so the
//! backend is pluggable: [`RedbCache`] is the default embedded adapter and
//! [`DisabledCache`] is the no-op adapter used when the cache is turned off
//! (`CACHE_ENABLED=false`) or when the cache file cannot be opened.
//!
//! Only S3 *metadata* responses are cached (bucket list, object listings,
//! object head metadata) as JSON with a short TTL. Credentials, secrets and
//! object contents are never stored. Every cache operation is best-effort:
//! failures are logged and treated as a cache miss so requests always fall
//! back to live S3 calls.

use std::{
    path::Path,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use redb::{
    Database, Durability, ReadableDatabase, ReadableTable, TableDefinition,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::config::Config;

const CACHE_TABLE: TableDefinition<&str, &[u8]> =
    TableDefinition::new("ls3c_cache_v1");

/// Storage adapter for cached S3 metadata responses.
///
/// Implementations must never fail a request: `get` returns `None` on any
/// error or expiry, and `put` / `invalidate_prefix` swallow errors after
/// logging them.
pub trait CacheStore: Send + Sync {
    /// Return the cached payload for `key`, or `None` on miss/expiry/error.
    fn get(&self, key: &str) -> Option<Vec<u8>>;
    /// Store `value` under `key` for `ttl_secs` seconds.
    fn put(&self, key: &str, value: &[u8], ttl_secs: u64);
    /// Remove every entry whose key starts with `prefix`.
    fn invalidate_prefix(&self, prefix: &str);
    /// Whether this adapter actually stores anything.
    fn enabled(&self) -> bool;
}

/// No-op adapter: caching disabled, every lookup is a miss.
pub struct DisabledCache;

impl CacheStore for DisabledCache {
    fn get(&self, _key: &str) -> Option<Vec<u8>> {
        None
    }

    fn put(&self, _key: &str, _value: &[u8], _ttl_secs: u64) {}

    fn invalidate_prefix(&self, _prefix: &str) {}

    fn enabled(&self) -> bool {
        false
    }
}

/// Embedded [redb](https://docs.rs/redb) adapter: a single pure-Rust file,
/// no external database process.
pub struct RedbCache {
    db: Database,
}

impl RedbCache {
    pub fn open(path: &Path) -> Result<Self, String> {
        if let Some(parent) =
            path.parent().filter(|p| !p.as_os_str().is_empty())
        {
            std::fs::create_dir_all(parent).map_err(|e| {
                format!(
                    "cannot create cache directory {}: {e}",
                    parent.display()
                )
            })?;
        }
        let db = Database::create(path).map_err(|e| {
            format!("cannot open cache file {}: {e}", path.display())
        })?;
        // Create the table up front so read transactions never fail with
        // "table does not exist" on a fresh cache file.
        let write_txn = db
            .begin_write()
            .map_err(|e| format!("cannot initialise cache: {e}"))?;
        write_txn
            .open_table(CACHE_TABLE)
            .map_err(|e| format!("cannot initialise cache table: {e}"))?;
        write_txn
            .commit()
            .map_err(|e| format!("cannot initialise cache: {e}"))?;
        Ok(Self { db })
    }
}

impl CacheStore for RedbCache {
    fn get(&self, key: &str) -> Option<Vec<u8>> {
        let read_txn = match self.db.begin_read() {
            Ok(txn) => txn,
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    "cache read failed; treating as miss"
                );
                return None;
            }
        };
        let table = match read_txn.open_table(CACHE_TABLE) {
            Ok(table) => table,
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    "cache table open failed; treating as miss"
                );
                return None;
            }
        };
        match table.get(key) {
            Ok(Some(guard)) => decode_entry(guard.value()),
            Ok(None) => None,
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    "cache get failed; treating as miss"
                );
                None
            }
        }
    }

    fn put(&self, key: &str, value: &[u8], ttl_secs: u64) {
        let entry = encode_entry(value, ttl_secs);
        let result = (|| -> Result<(), String> {
            let mut write_txn =
                self.db.begin_write().map_err(|e| e.to_string())?;
            // This is a cache, not a source of truth: skip fsync so writes
            // stay cheap. A crash may lose recent entries, which only costs
            // a live S3 call on the next request.
            let _ = write_txn.set_durability(Durability::None);
            {
                let mut table = write_txn
                    .open_table(CACHE_TABLE)
                    .map_err(|e| e.to_string())?;
                table
                    .insert(key, entry.as_slice())
                    .map_err(|e| e.to_string())?;
            }
            write_txn.commit().map_err(|e| e.to_string())
        })();
        if let Err(e) = result {
            tracing::warn!(
                error = %e,
                "cache put failed; continuing without caching"
            );
        }
    }

    fn invalidate_prefix(&self, prefix: &str) {
        let result = (|| -> Result<(), String> {
            let mut write_txn =
                self.db.begin_write().map_err(|e| e.to_string())?;
            let _ = write_txn.set_durability(Durability::None);
            {
                let mut table = write_txn
                    .open_table(CACHE_TABLE)
                    .map_err(|e| e.to_string())?;
                let keys: Vec<String> = {
                    let iter = table.iter().map_err(|e| e.to_string())?;
                    iter.filter_map(|entry| entry.ok())
                        .map(|(k, _v)| k.value().to_string())
                        .filter(|k| k.starts_with(prefix))
                        .collect()
                };
                for key in &keys {
                    table
                        .remove(key.as_str())
                        .map_err(|e| e.to_string())?;
                }
            }
            write_txn.commit().map_err(|e| e.to_string())
        })();
        if let Err(e) = result {
            tracing::warn!(
                error = %e,
                "cache invalidation failed; entries will expire by TTL"
            );
        }
    }

    fn enabled(&self) -> bool {
        true
    }
}

/// Build the cache adapter from config. The cache is ON by default; it only
/// falls back to the disabled adapter when explicitly turned off or when the
/// cache file cannot be opened (e.g. read-only filesystem without a volume),
/// in which case ls3c keeps working with live S3 calls.
pub fn build_cache(cfg: &Config) -> Arc<dyn CacheStore> {
    if !cfg.cache_enabled {
        tracing::info!("metadata cache disabled via CACHE_ENABLED=false");
        return Arc::new(DisabledCache);
    }
    match RedbCache::open(Path::new(&cfg.cache_path)) {
        Ok(cache) => {
            tracing::info!(
                path = %cfg.cache_path,
                ttl_secs = cfg.cache_ttl_secs,
                "embedded redb metadata cache enabled"
            );
            Arc::new(cache)
        }
        Err(e) => {
            tracing::warn!(
                error = %e,
                path = %cfg.cache_path,
                "metadata cache unavailable; continuing without it \
                 (set CACHE_PATH to a writable location or CACHE_ENABLED=false)"
            );
            Arc::new(DisabledCache)
        }
    }
}

#[derive(Serialize, Deserialize)]
struct CacheEntry {
    expires_at: u64,
    /// Base64-free payload: cached responses are JSON text.
    payload: String,
}

fn encode_entry(value: &[u8], ttl_secs: u64) -> Vec<u8> {
    let entry = CacheEntry {
        expires_at: unix_now().saturating_add(ttl_secs),
        payload: String::from_utf8_lossy(value).into_owned(),
    };
    serde_json::to_vec(&entry).unwrap_or_default()
}

fn decode_entry(raw: &[u8]) -> Option<Vec<u8>> {
    let entry: CacheEntry = serde_json::from_slice(raw).ok()?;
    if entry.expires_at <= unix_now() {
        return None;
    }
    Some(entry.payload.into_bytes())
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Short fingerprint identifying one S3 connection (endpoint + region +
/// access key id) so entries from different backends/accounts never collide.
/// The secret key is deliberately not an input, and only a truncated hash is
/// stored in cache keys.
pub fn scope_fingerprint(cfg: &Config) -> String {
    let endpoint = cfg.s3_endpoint.as_deref().unwrap_or("aws-default");
    let access_key = cfg.s3_access_key.as_deref().unwrap_or("sdk-chain");
    let digest = Sha256::digest(
        format!("{endpoint}|{}|{access_key}", cfg.s3_region).as_bytes(),
    );
    hex_prefix(&digest, 16)
}

pub fn buckets_key(scope: &str) -> String {
    format!("v1|{scope}|buckets")
}

pub fn list_key(
    scope: &str,
    bucket: &str,
    prefix: &str,
    token: Option<&str>,
) -> String {
    let digest =
        Sha256::digest(format!("{prefix}\0{}", token.unwrap_or("")).as_bytes());
    format!("v1|{scope}|list|{bucket}|{}", hex_prefix(&digest, 32))
}

/// Prefix covering every cached listing for one bucket; used to invalidate
/// after an upload/delete in that bucket.
pub fn list_bucket_prefix(scope: &str, bucket: &str) -> String {
    format!("v1|{scope}|list|{bucket}|")
}

pub fn meta_key(scope: &str, bucket: &str, key: &str) -> String {
    let digest = Sha256::digest(key.as_bytes());
    format!("v1|{scope}|meta|{bucket}|{}", hex_prefix(&digest, 32))
}

fn hex_prefix(bytes: &[u8], chars: usize) -> String {
    let mut out = String::with_capacity(chars);
    for byte in bytes {
        if out.len() >= chars {
            break;
        }
        out.push_str(&format!("{byte:02x}"));
    }
    out.truncate(chars);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_cache_path(name: &str) -> std::path::PathBuf {
        let mut path = std::env::temp_dir();
        path.push(format!(
            "ls3c-cache-test-{}-{name}.redb",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        path
    }

    #[test]
    fn redb_put_get_round_trip() {
        let path = temp_cache_path("round-trip");
        let cache = RedbCache::open(&path).unwrap();
        assert!(cache.enabled());
        assert!(cache.get("missing").is_none());
        cache.put("k1", br#"{"ok":true}"#, 60);
        assert_eq!(cache.get("k1").unwrap(), br#"{"ok":true}"#.to_vec());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn expired_entries_are_misses() {
        let path = temp_cache_path("expiry");
        let cache = RedbCache::open(&path).unwrap();
        cache.put("k1", b"{}", 0);
        assert!(cache.get("k1").is_none());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn invalidate_prefix_removes_only_matching_bucket() {
        let path = temp_cache_path("invalidate");
        let cache = RedbCache::open(&path).unwrap();
        let scope = "scope1";
        cache.put(&list_key(scope, "media", "", None), b"{}", 60);
        cache.put(&list_key(scope, "media", "photos/", None), b"{}", 60);
        cache.put(&list_key(scope, "backups", "", None), b"{}", 60);
        cache.invalidate_prefix(&list_bucket_prefix(scope, "media"));
        assert!(cache.get(&list_key(scope, "media", "", None)).is_none());
        assert!(
            cache
                .get(&list_key(scope, "media", "photos/", None))
                .is_none()
        );
        assert!(cache.get(&list_key(scope, "backups", "", None)).is_some());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn disabled_cache_never_stores() {
        let cache = DisabledCache;
        assert!(!cache.enabled());
        cache.put("k1", b"{}", 60);
        assert!(cache.get("k1").is_none());
        cache.invalidate_prefix("k");
    }

    #[test]
    fn keys_are_scoped_and_unambiguous() {
        // Different scopes (backends/accounts) must not collide.
        assert_ne!(
            list_key("scope-a", "media", "", None),
            list_key("scope-b", "media", "", None)
        );
        // Prefix/token pairs that would collide under naive joining differ.
        assert_ne!(
            list_key("s", "media", "a|b", None),
            list_key("s", "media", "a", Some("b|"))
        );
        // Continuation token is part of the key.
        assert_ne!(
            list_key("s", "media", "", None),
            list_key("s", "media", "", Some("tok"))
        );
        assert_ne!(buckets_key("s"), list_key("s", "media", "", None));
    }
}
