//! Optional embedded metadata cache.
//!
//! The cache sits behind the [`CacheStore`] storage-adapter trait so the
//! backend is pluggable: [`RedbCache`] is the default embedded adapter and
//! [`DisabledCache`] is the no-op adapter used when the cache is turned off
//! (`CACHE_ENABLED=false`) or when the cache file cannot be opened.
//!
//! S3 *metadata* responses are cached (bucket list, object listings,
//! object head metadata) as JSON with a short TTL. Thumbnail bytes and
//! full image bytes (up to a per-object size cap) are cached as blobs with
//! **no TTL**: their keys embed the object's S3 version metadata (ETag, or
//! last-modified + size as fallback), so an entry is only ever served while
//! the object's metadata is unchanged and becomes unreachable the moment
//! the metadata changes. Credentials and secrets are never stored. Every
//! cache operation is best-effort: failures are logged and treated as a
//! cache miss so requests always fall back to live S3 calls.

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, RwLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use redb::{
    Database, Durability, ReadableDatabase, ReadableTable, TableDefinition,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::config::Config;

const CACHE_TABLE: TableDefinition<&str, &[u8]> =
    TableDefinition::new("ls3c_cache_v1");
/// Blob payloads (thumbnail / image bytes), keyed by versioned blob keys.
const BLOB_TABLE: TableDefinition<&str, &[u8]> =
    TableDefinition::new("ls3c_blobs_v1");
/// Blob sidecar metadata (content type, ETag, size, stored-at) kept apart
/// from payloads so eviction accounting never reads image bytes.
const BLOB_META_TABLE: TableDefinition<&str, &[u8]> =
    TableDefinition::new("ls3c_blob_meta_v1");

/// A cached thumbnail/image payload with the headers needed to serve it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedBlob {
    pub bytes: Vec<u8>,
    pub content_type: String,
    pub etag: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct BlobMeta {
    content_type: String,
    etag: Option<String>,
    size: u64,
    stored_at: u64,
}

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

    /// Return cached blob bytes for a versioned blob `key`, if present.
    /// Blobs have no TTL: the key embeds the object's S3 version metadata,
    /// so a hit is only possible while that metadata is unchanged.
    fn get_blob(&self, _key: &str) -> Option<CachedBlob> {
        None
    }
    /// Store blob `bytes` under a versioned blob `key`. Implementations
    /// enforce the total blob size cap with oldest-first eviction and skip
    /// single blobs larger than the whole cap.
    fn put_blob(
        &self,
        _key: &str,
        _content_type: &str,
        _etag: Option<&str>,
        _bytes: &[u8],
    ) {
    }
    /// Remove every blob whose key starts with `prefix` (one object's
    /// thumbnails/images across widths and versions).
    fn invalidate_blob_prefix(&self, _prefix: &str) {}
    /// Unload in-memory cache state if idle for at least `idle_for`.
    /// Returns `true` if resources were released.
    fn reclaim_if_idle(&self, _idle_for: Duration) -> bool {
        false
    }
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
///
/// The in-memory page cache is explicitly bounded via `cache_mem_bytes`, and
/// the `Database` handle can be dropped after an idle period (and lazily
/// reopened on the next request) so cached pages are returned to the OS.
pub struct RedbCache {
    path: PathBuf,
    /// Total byte cap for blob entries; oldest entries are evicted first.
    max_blob_bytes: u64,
    /// Byte cap for redb's in-memory page cache.
    cache_mem_bytes: usize,
    db: RwLock<Option<Database>>,
    last_access_secs: AtomicU64,
}

impl RedbCache {
    pub fn open(
        path: &Path,
        max_blob_bytes: u64,
        cache_mem_bytes: usize,
    ) -> Result<Self, String> {
        let db = open_database(path, cache_mem_bytes)?;
        Ok(Self {
            path: path.to_path_buf(),
            max_blob_bytes,
            cache_mem_bytes,
            db: RwLock::new(Some(db)),
            last_access_secs: AtomicU64::new(unix_now()),
        })
    }

    fn touch(&self) {
        self.last_access_secs.store(unix_now(), Ordering::Relaxed);
    }

    fn with_db<R>(&self, f: impl FnOnce(&Database) -> R) -> Option<R> {
        self.touch();

        // Fast path: database is already open.
        {
            let guard = self.db.read().ok()?;
            if let Some(db) = guard.as_ref() {
                return Some(f(db));
            }
        }

        // Slow path: database was unloaded while idle; reopen lazily.
        let mut guard = self.db.write().ok()?;
        if guard.is_none() {
            match open_database(&self.path, self.cache_mem_bytes) {
                Ok(db) => {
                    tracing::debug!(
                        path = %self.path.display(),
                        cache_mem_bytes = self.cache_mem_bytes,
                        "reopened redb cache after idle unload"
                    );
                    *guard = Some(db);
                }
                Err(e) => {
                    tracing::warn!(
                        error = %e,
                        path = %self.path.display(),
                        "failed to reopen idle-unloaded redb cache; treating as miss"
                    );
                    return None;
                }
            }
        }
        guard.as_ref().map(f)
    }
}

fn open_database(
    path: &Path,
    cache_mem_bytes: usize,
) -> Result<Database, String> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|e| {
            format!(
                "cannot create cache directory {}: {e}",
                parent.display()
            )
        })?;
    }
    let mut builder = Database::builder();
    builder.set_cache_size(cache_mem_bytes);
    let db = builder.create(path).map_err(|e| {
        format!("cannot open cache file {}: {e}", path.display())
    })?;
    // Create the tables up front so read transactions never fail with
    // "table does not exist" on a fresh cache file.
    let write_txn = db
        .begin_write()
        .map_err(|e| format!("cannot initialise cache: {e}"))?;
    write_txn
        .open_table(CACHE_TABLE)
        .map_err(|e| format!("cannot initialise cache table: {e}"))?;
    write_txn
        .open_table(BLOB_TABLE)
        .map_err(|e| format!("cannot initialise blob table: {e}"))?;
    write_txn
        .open_table(BLOB_META_TABLE)
        .map_err(|e| format!("cannot initialise blob meta table: {e}"))?;
    write_txn
        .commit()
        .map_err(|e| format!("cannot initialise cache: {e}"))?;
    Ok(db)
}

impl CacheStore for RedbCache {
    fn get(&self, key: &str) -> Option<Vec<u8>> {
        self.with_db(|db| {
            let read_txn = match db.begin_read() {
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
        })?
    }

    fn put(&self, key: &str, value: &[u8], ttl_secs: u64) {
        let entry = encode_entry(value, ttl_secs);
        let Some(result) = self.with_db(|db| -> Result<(), String> {
            let mut write_txn = db.begin_write().map_err(|e| e.to_string())?;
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
        }) else {
            return;
        };
        if let Err(e) = result {
            tracing::warn!(
                error = %e,
                "cache put failed; continuing without caching"
            );
        }
    }

    fn invalidate_prefix(&self, prefix: &str) {
        let Some(result) = self.with_db(|db| -> Result<(), String> {
            let mut write_txn = db.begin_write().map_err(|e| e.to_string())?;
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
                    table.remove(key.as_str()).map_err(|e| e.to_string())?;
                }
            }
            write_txn.commit().map_err(|e| e.to_string())
        }) else {
            return;
        };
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

    fn get_blob(&self, key: &str) -> Option<CachedBlob> {
        self.with_db(|db| {
            let read_txn = db.begin_read().ok()?;
            let meta_table = read_txn.open_table(BLOB_META_TABLE).ok()?;
            let meta_guard = meta_table.get(key).ok()??;
            let meta: BlobMeta =
                serde_json::from_slice(meta_guard.value()).ok()?;
            let blob_table = read_txn.open_table(BLOB_TABLE).ok()?;
            let guard = blob_table.get(key).ok()??;
            Some(CachedBlob {
                bytes: guard.value().to_vec(),
                content_type: meta.content_type,
                etag: meta.etag,
            })
        })?
    }

    fn put_blob(
        &self,
        key: &str,
        content_type: &str,
        etag: Option<&str>,
        bytes: &[u8],
    ) {
        if bytes.len() as u64 > self.max_blob_bytes {
            tracing::debug!(
                size = bytes.len(),
                cap = self.max_blob_bytes,
                "blob larger than total cache cap; not caching"
            );
            return;
        }
        let meta = BlobMeta {
            content_type: content_type.to_string(),
            etag: etag.map(str::to_string),
            size: bytes.len() as u64,
            stored_at: unix_now(),
        };
        let Ok(meta_raw) = serde_json::to_vec(&meta) else {
            return;
        };
        let Some(result) = self.with_db(|db| -> Result<(), String> {
            let mut write_txn = db.begin_write().map_err(|e| e.to_string())?;
            let _ = write_txn.set_durability(Durability::None);
            {
                let mut blobs = write_txn
                    .open_table(BLOB_TABLE)
                    .map_err(|e| e.to_string())?;
                let mut metas = write_txn
                    .open_table(BLOB_META_TABLE)
                    .map_err(|e| e.to_string())?;
                blobs.insert(key, bytes).map_err(|e| e.to_string())?;
                metas
                    .insert(key, meta_raw.as_slice())
                    .map_err(|e| e.to_string())?;
                evict_blobs_over_cap(
                    &mut blobs,
                    &mut metas,
                    self.max_blob_bytes,
                    key,
                )?;
            }
            write_txn.commit().map_err(|e| e.to_string())
        }) else {
            return;
        };
        if let Err(e) = result {
            tracing::warn!(
                error = %e,
                "blob cache put failed; continuing without caching"
            );
        }
    }

    fn invalidate_blob_prefix(&self, prefix: &str) {
        let Some(result) = self.with_db(|db| -> Result<(), String> {
            let mut write_txn = db.begin_write().map_err(|e| e.to_string())?;
            let _ = write_txn.set_durability(Durability::None);
            {
                let mut blobs = write_txn
                    .open_table(BLOB_TABLE)
                    .map_err(|e| e.to_string())?;
                let mut metas = write_txn
                    .open_table(BLOB_META_TABLE)
                    .map_err(|e| e.to_string())?;
                let keys: Vec<String> = {
                    let iter = metas.iter().map_err(|e| e.to_string())?;
                    iter.filter_map(|entry| entry.ok())
                        .map(|(k, _v)| k.value().to_string())
                        .filter(|k| k.starts_with(prefix))
                        .collect()
                };
                for key in &keys {
                    blobs.remove(key.as_str()).map_err(|e| e.to_string())?;
                    metas.remove(key.as_str()).map_err(|e| e.to_string())?;
                }
            }
            write_txn.commit().map_err(|e| e.to_string())
        }) else {
            return;
        };
        if let Err(e) = result {
            tracing::warn!(
                error = %e,
                "blob cache invalidation failed; versioned keys keep \
                 stale entries unreachable"
            );
        }
    }

    fn reclaim_if_idle(&self, idle_for: Duration) -> bool {
        let now = unix_now();
        let last = self.last_access_secs.load(Ordering::Relaxed);
        if now.saturating_sub(last) < idle_for.as_secs() {
            return false;
        }
        let Ok(mut guard) = self.db.write() else {
            return false;
        };
        // Re-check under the write lock in case a request arrived while waiting.
        let now = unix_now();
        let last = self.last_access_secs.load(Ordering::Relaxed);
        if guard.is_none() || now.saturating_sub(last) < idle_for.as_secs() {
            return false;
        }
        let dropped = guard.take();
        drop(guard);
        // Drop the Database outside the lock so redb frees its page cache.
        drop(dropped);
        true
    }
}

/// Evict oldest blob entries (by stored-at, sidecar metadata only) until
/// total blob bytes fit `cap`. `keep_key` (the entry just written) is
/// evicted last. Metadata-table entries are never touched here.
fn evict_blobs_over_cap(
    blobs: &mut redb::Table<'_, &str, &[u8]>,
    metas: &mut redb::Table<'_, &str, &[u8]>,
    cap: u64,
    keep_key: &str,
) -> Result<(), String> {
    let mut entries: Vec<(u64, String, u64)> = Vec::new();
    let mut total: u64 = 0;
    {
        let iter = metas.iter().map_err(|e| e.to_string())?;
        for entry in iter {
            let Ok((k, v)) = entry else { continue };
            if let Ok(meta) = serde_json::from_slice::<BlobMeta>(v.value()) {
                total = total.saturating_add(meta.size);
                entries.push((
                    meta.stored_at,
                    k.value().to_string(),
                    meta.size,
                ));
            }
        }
    }
    if total <= cap {
        return Ok(());
    }
    // Oldest first; the just-written entry sorts last regardless of age.
    entries.sort_by(|a, b| {
        (a.1 == keep_key)
            .cmp(&(b.1 == keep_key))
            .then(a.0.cmp(&b.0))
    });
    for (_stored_at, key, size) in entries {
        if total <= cap {
            break;
        }
        blobs.remove(key.as_str()).map_err(|e| e.to_string())?;
        metas.remove(key.as_str()).map_err(|e| e.to_string())?;
        total = total.saturating_sub(size);
    }
    Ok(())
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
    match RedbCache::open(
        Path::new(&cfg.cache_path),
        cfg.cache_max_mb.saturating_mul(1024 * 1024),
        cfg.cache_mem_mb.saturating_mul(1024 * 1024),
    ) {
        Ok(cache) => {
            tracing::info!(
                path = %cfg.cache_path,
                ttl_secs = cfg.cache_ttl_secs,
                blob_max_mb = cfg.cache_max_mb,
                cache_mem_mb = cfg.cache_mem_mb,
                cache_idle_unload_secs = cfg.cache_idle_unload_secs,
                image_max_mb = cfg.cache_image_max_mb,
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

pub fn summary_key(scope: &str, bucket: &str) -> String {
    format!("v1|{scope}|summary|{bucket}")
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

/// Object version identity for blob keys: the S3 ETag when present, else
/// last-modified + size. Blob entries are invalidated *only* when this
/// metadata changes — a changed version produces a different blob key, so
/// stale bytes become unreachable and are reclaimed by eviction.
pub fn object_version(
    etag: Option<&str>,
    last_modified: Option<&str>,
    size: Option<i64>,
) -> String {
    match etag
        .map(|e| e.trim().trim_matches('"'))
        .filter(|e| !e.is_empty())
    {
        Some(tag) => format!("etag:{tag}"),
        None => {
            format!("lm:{}:{}", last_modified.unwrap_or(""), size.unwrap_or(0))
        }
    }
}

/// Versioned blob key for one thumbnail (`kind = "thumb"`, `variant` =
/// width) or full image (`kind = "image"`, `variant` = "orig"). The object
/// key and version are hashed so keys stay bounded and unambiguous, while
/// scope/kind/bucket/object-hash form a prefix for per-object invalidation.
pub fn blob_key(
    scope: &str,
    kind: &str,
    bucket: &str,
    key: &str,
    version: &str,
    variant: &str,
) -> String {
    let key_digest = Sha256::digest(key.as_bytes());
    let version_digest = Sha256::digest(version.as_bytes());
    format!(
        "v1|{scope}|blob|{kind}|{bucket}|{}|{}|{variant}",
        hex_prefix(&key_digest, 32),
        hex_prefix(&version_digest, 32)
    )
}

/// Prefix covering every cached blob of one kind for one object, across
/// widths and versions; used to drop them on upload/delete through ls3c.
pub fn blob_object_prefix(
    scope: &str,
    kind: &str,
    bucket: &str,
    key: &str,
) -> String {
    let key_digest = Sha256::digest(key.as_bytes());
    format!(
        "v1|{scope}|blob|{kind}|{bucket}|{}|",
        hex_prefix(&key_digest, 32)
    )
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

    const TEST_MEM_CAP: usize = 4 * 1024 * 1024;

    #[test]
    fn redb_put_get_round_trip() {
        let path = temp_cache_path("round-trip");
        let cache = RedbCache::open(&path, 1024 * 1024, TEST_MEM_CAP).unwrap();
        assert!(cache.enabled());
        assert!(cache.get("missing").is_none());
        cache.put("k1", br#"{"ok":true}"#, 60);
        assert_eq!(cache.get("k1").unwrap(), br#"{"ok":true}"#.to_vec());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn redb_unloads_when_idle_and_reopens_lazily() {
        let path = temp_cache_path("idle-unload");
        let cache = RedbCache::open(&path, 1024 * 1024, TEST_MEM_CAP).unwrap();
        cache.put("k1", br#"{"ok":true}"#, 60);
        cache.put_blob("b1", "image/jpeg", Some("\"e1\""), b"img-bytes");

        // Freshly accessed: should not unload for a 60s threshold.
        assert!(!cache.reclaim_if_idle(Duration::from_secs(60)));

        // Backdate last access so idle threshold is exceeded.
        cache
            .last_access_secs
            .store(unix_now().saturating_sub(120), Ordering::Relaxed);
        assert!(cache.reclaim_if_idle(Duration::from_secs(60)));
        // Already unloaded: calling again is a no-op returning false.
        assert!(!cache.reclaim_if_idle(Duration::from_secs(60)));
        assert!(cache.db.read().unwrap().is_none());

        // Subsequent reads transparently reopen the database with persisted data.
        assert_eq!(cache.get("k1").unwrap(), br#"{"ok":true}"#.to_vec());
        assert_eq!(cache.get_blob("b1").unwrap().bytes, b"img-bytes".to_vec());
        assert!(cache.db.read().unwrap().is_some());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn expired_entries_are_misses() {
        let path = temp_cache_path("expiry");
        let cache = RedbCache::open(&path, 1024 * 1024, TEST_MEM_CAP).unwrap();
        cache.put("k1", b"{}", 0);
        assert!(cache.get("k1").is_none());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn invalidate_prefix_removes_only_matching_bucket() {
        let path = temp_cache_path("invalidate");
        let cache = RedbCache::open(&path, 1024 * 1024, TEST_MEM_CAP).unwrap();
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

    #[test]
    fn blob_round_trip_preserves_content_type_and_etag() {
        let path = temp_cache_path("blob-round-trip");
        let cache = RedbCache::open(&path, 1024 * 1024, TEST_MEM_CAP).unwrap();
        let key = blob_key(
            "s",
            "thumb",
            "media",
            "a/b.jpg",
            &object_version(Some("\"abc\""), None, Some(10)),
            "400",
        );
        assert!(cache.get_blob(&key).is_none());
        cache.put_blob(&key, "image/jpeg", Some("\"abc-w400\""), b"jpeg-bytes");
        let hit = cache.get_blob(&key).unwrap();
        assert_eq!(hit.bytes, b"jpeg-bytes".to_vec());
        assert_eq!(hit.content_type, "image/jpeg");
        assert_eq!(hit.etag.as_deref(), Some("\"abc-w400\""));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn blob_key_changes_only_when_metadata_changes() {
        let v1 = object_version(Some("\"etag-1\""), Some("t1"), Some(100));
        let v1_again = object_version(Some("etag-1"), Some("t2"), Some(999));
        let v2 = object_version(Some("\"etag-2\""), Some("t1"), Some(100));
        // Same ETag -> same version/key even if other fields differ.
        assert_eq!(v1, v1_again);
        let k1 = blob_key("s", "image", "media", "a.jpg", &v1, "orig");
        assert_eq!(
            k1,
            blob_key("s", "image", "media", "a.jpg", &v1_again, "orig")
        );
        // Changed ETag -> different key, so stale bytes are unreachable.
        assert_ne!(k1, blob_key("s", "image", "media", "a.jpg", &v2, "orig"));
        // Width variant and kind are part of the key.
        assert_ne!(
            blob_key("s", "thumb", "media", "a.jpg", &v1, "400"),
            blob_key("s", "thumb", "media", "a.jpg", &v1, "128")
        );
        assert_ne!(k1, blob_key("s", "thumb", "media", "a.jpg", &v1, "orig"));
        // Without ETag, last-modified + size is the version.
        assert_ne!(
            object_version(None, Some("t1"), Some(100)),
            object_version(None, Some("t1"), Some(101))
        );
        assert_eq!(
            object_version(None, Some("t1"), Some(100)),
            object_version(None, Some("t1"), Some(100))
        );
    }

    #[test]
    fn blob_eviction_drops_oldest_over_cap() {
        let path = temp_cache_path("blob-eviction");
        // Cap fits two 400-byte blobs, not three.
        let cache = RedbCache::open(&path, 1000, TEST_MEM_CAP).unwrap();
        let v = object_version(Some("e"), None, None);
        let k = |name: &str| blob_key("s", "thumb", "media", name, &v, "400");
        cache.put_blob(&k("a.jpg"), "image/jpeg", None, &[1u8; 400]);
        // stored_at has second granularity; make ordering deterministic by
        // rewriting a.jpg's age via a second put after a tick is overkill —
        // eviction sorts by stored_at then keeps newest write last, so the
        // third put must evict one of the first two, never itself.
        cache.put_blob(&k("b.jpg"), "image/jpeg", None, &[2u8; 400]);
        cache.put_blob(&k("c.jpg"), "image/jpeg", None, &[3u8; 400]);
        assert!(cache.get_blob(&k("c.jpg")).is_some());
        let survivors = [&k("a.jpg"), &k("b.jpg")]
            .iter()
            .filter(|key| cache.get_blob(key).is_some())
            .count();
        assert_eq!(survivors, 1);
        // A single blob larger than the whole cap is never stored.
        cache.put_blob(&k("big.jpg"), "image/jpeg", None, &[4u8; 2000]);
        assert!(cache.get_blob(&k("big.jpg")).is_none());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn invalidate_blob_prefix_drops_only_that_object() {
        let path = temp_cache_path("blob-invalidate");
        let cache = RedbCache::open(&path, 1024 * 1024, TEST_MEM_CAP).unwrap();
        let v = object_version(Some("e1"), None, None);
        let thumb_a = blob_key("s", "thumb", "media", "a.jpg", &v, "400");
        let image_a = blob_key("s", "image", "media", "a.jpg", &v, "orig");
        let thumb_b = blob_key("s", "thumb", "media", "b.jpg", &v, "400");
        cache.put_blob(&thumb_a, "image/jpeg", None, b"ta");
        cache.put_blob(&image_a, "image/png", None, b"ia");
        cache.put_blob(&thumb_b, "image/jpeg", None, b"tb");
        cache.invalidate_blob_prefix(&blob_object_prefix(
            "s", "thumb", "media", "a.jpg",
        ));
        cache.invalidate_blob_prefix(&blob_object_prefix(
            "s", "image", "media", "a.jpg",
        ));
        assert!(cache.get_blob(&thumb_a).is_none());
        assert!(cache.get_blob(&image_a).is_none());
        assert!(cache.get_blob(&thumb_b).is_some());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn disabled_cache_never_stores_blobs() {
        let cache = DisabledCache;
        cache.put_blob("k", "image/jpeg", None, b"bytes");
        assert!(cache.get_blob("k").is_none());
        cache.invalidate_blob_prefix("k");
    }
}
