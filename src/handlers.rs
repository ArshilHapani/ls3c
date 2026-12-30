use std::{net::SocketAddr, sync::Arc, time::Duration};

use axum::{
    Json,
    body::Body,
    extract::{ConnectInfo, Path, Query, State},
    http::{
        Extensions, HeaderMap, HeaderValue, StatusCode,
        header::{
            ACCEPT_RANGES, CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_LENGTH,
            CONTENT_RANGE, CONTENT_TYPE, ETAG, IF_NONE_MATCH, RANGE,
            SET_COOKIE,
        },
    },
    response::{Html, IntoResponse, Response},
};
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use tokio_util::io::ReaderStream;

use crate::{
    auth::{
        RateLimiter, build_clear_cookie, build_session_cookie,
        extract_client_ip, is_authenticated, is_request_secure, sign_token,
        unix_now, verify_credentials,
    },
    cache::{self, CacheStore},
    config::Config,
    error::AppError,
    memory,
    s3::{BucketInfo, GetObjectOutcome, S3Service},
    thumb::{ThumbMeta, ThumbOutcome, ThumbService, etag_matches},
};

const INDEX_HTML: &str = include_str!("../static/index.html");
const MANIFEST_JSON: &str = include_str!("../static/manifest.json");
const LOGO_PNG: &[u8] = include_bytes!("../static/ls3c.png");

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<Config>,
    pub s3: Option<S3Service>,
    pub thumb: ThumbService,
    pub rate_limiter: RateLimiter,
    /// Embedded metadata cache adapter (on by default; see `cache` module).
    pub cache: Arc<dyn CacheStore>,
    /// Fingerprint of the configured S3 connection, scoping cache keys.
    pub cache_scope: String,
}

#[derive(Serialize)]
pub struct AuthStatusResponse {
    pub auth_enabled: bool,
    pub authenticated: bool,
    pub app_title: String,
    pub read_only: bool,
}

#[derive(Deserialize)]
pub struct LoginRequest {
    pub username: String,
    pub password: String,
}

#[derive(Deserialize)]
pub struct ListObjectsQuery {
    pub prefix: Option<String>,
    pub token: Option<String>,
}

#[derive(Deserialize)]
pub struct ObjectQuery {
    pub key: String,
    pub download: Option<String>,
}

#[derive(Deserialize)]
pub struct FolderQuery {
    pub prefix: String,
}

#[derive(Deserialize)]
pub struct ThumbQuery {
    pub key: String,
    pub w: Option<u32>,
}

pub async fn index() -> impl IntoResponse {
    // The index embeds all JS/CSS; no-cache forces revalidation so a
    // deployed fix can't be masked by heuristic browser caching
    // (notably Safari). Thumbnail/image API caching is unchanged.
    ([(CACHE_CONTROL, "no-cache")], Html(INDEX_HTML))
}

pub async fn manifest() -> impl IntoResponse {
    (
        [(CONTENT_TYPE, "application/manifest+json; charset=utf-8")],
        MANIFEST_JSON,
    )
}

pub async fn logo() -> impl IntoResponse {
    (
        [
            (CONTENT_TYPE, "image/png"),
            (CACHE_CONTROL, "public, max-age=86400"),
        ],
        LOGO_PNG,
    )
}

pub async fn health() -> &'static str {
    "ok"
}

pub async fn auth_status(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Json<AuthStatusResponse> {
    let auth = &state.config.auth;
    let authenticated = if !auth.enabled {
        true
    } else {
        is_authenticated(auth, &headers, unix_now()).is_some()
    };

    Json(AuthStatusResponse {
        auth_enabled: auth.enabled,
        authenticated,
        app_title: state.config.app_title.clone(),
        read_only: state.config.read_only,
    })
}

pub async fn login(
    State(state): State<AppState>,
    extensions: Extensions,
    headers: HeaderMap,
    Json(payload): Json<LoginRequest>,
) -> Result<Response, AppError> {
    let connect_info = extensions.get::<ConnectInfo<SocketAddr>>();
    let ip = extract_client_ip(&headers, connect_info);
    state.rate_limiter.check_and_record(ip)?;

    let auth = &state.config.auth;
    if !auth.enabled {
        return Ok(StatusCode::NO_CONTENT.into_response());
    }

    if !verify_credentials(auth, &payload.username, &payload.password)? {
        return Err(AppError::Unauthorized);
    }

    let now = unix_now();
    let ttl_seconds = auth.session_ttl_days.saturating_mul(86_400);
    let token =
        sign_token(&auth.session_secret, &payload.username, ttl_seconds, now)?;
    let secure = is_request_secure(auth, &headers, false);
    let cookie = build_session_cookie(&token, ttl_seconds, secure);

    let mut res = Json(serde_json::json!({ "ok": true })).into_response();
    if let Ok(val) = HeaderValue::from_str(&cookie) {
        res.headers_mut().append(SET_COOKIE, val);
    }
    Ok(res)
}

pub async fn logout(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    let secure = is_request_secure(&state.config.auth, &headers, false);
    let cookie = build_clear_cookie(secure);
    let mut res = Json(serde_json::json!({ "ok": true })).into_response();
    if let Ok(val) = HeaderValue::from_str(&cookie) {
        res.headers_mut().append(SET_COOKIE, val);
    }
    res
}

/// Return a cached JSON payload for `key`, if present and unexpired.
fn cached_json(state: &AppState, key: &str) -> Option<Json<serde_json::Value>> {
    let raw = state.cache.get(key)?;
    serde_json::from_slice::<serde_json::Value>(&raw)
        .ok()
        .map(Json)
}

/// Serialize `value` as JSON, store it in the cache, and return it.
fn store_and_return_json<T: Serialize>(
    state: &AppState,
    key: &str,
    value: &T,
) -> Json<serde_json::Value> {
    let json = serde_json::to_value(value).unwrap_or_default();
    if let Ok(raw) = serde_json::to_vec(&json) {
        state.cache.put(key, &raw, state.config.cache_ttl_secs);
    }
    Json(json)
}

/// Current object metadata resolved through the TTL metadata cache (live
/// head-object on miss). This is the validation step for blob serving: the
/// version identity derived from it keys thumbnail/image blobs, so cached
/// bytes are served only while S3 metadata is unchanged, and an external
/// change is picked up once this metadata refreshes (within
/// `CACHE_TTL_SECS`) or immediately on ls3c upload/delete invalidation.
/// Returns `None` when metadata cannot be resolved (e.g. head not
/// permitted); callers then fall back to live S3 serving, uncached.
struct ResolvedMeta {
    version: String,
    etag: Option<String>,
    content_type: Option<String>,
    size: Option<i64>,
}

async fn resolve_meta(
    state: &AppState,
    bucket: &str,
    key: &str,
) -> Option<ResolvedMeta> {
    let meta_cache_key = cache::meta_key(&state.cache_scope, bucket, key);
    let value = match cached_json(state, &meta_cache_key) {
        Some(Json(value)) => value,
        None => {
            let s3 = state.s3.as_ref()?;
            let meta = s3.head_object(bucket, key).await.ok()?;
            let Json(value) =
                store_and_return_json(state, &meta_cache_key, &meta);
            value
        }
    };
    let etag = value
        .get("etag")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let last_modified = value.get("last_modified").and_then(|v| v.as_str());
    let size = value.get("content_length").and_then(|v| v.as_i64());
    let content_type = value
        .get("content_type")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    Some(ResolvedMeta {
        version: cache::object_version(etag.as_deref(), last_modified, size),
        etag,
        content_type,
        size,
    })
}

fn image_max_bytes(state: &AppState) -> u64 {
    state.config.cache_image_max_mb.saturating_mul(1024 * 1024)
}

fn is_image_content_type(content_type: Option<&str>) -> bool {
    content_type.is_some_and(|ct| ct.to_ascii_lowercase().starts_with("image/"))
}

pub async fn list_buckets(
    State(state): State<AppState>,
) -> Result<Json<serde_json::Value>, AppError> {
    if let Some(configured) = &state.config.s3_buckets {
        let buckets: Vec<BucketInfo> = configured
            .iter()
            .map(|name| BucketInfo {
                name: name.clone(),
                creation_date: None,
            })
            .collect();
        return Ok(Json(serde_json::to_value(&buckets).unwrap_or_default()));
    }
    let key = cache::buckets_key(&state.cache_scope);
    if let Some(hit) = cached_json(&state, &key) {
        return Ok(hit);
    }
    let s3 = require_s3(&state)?;
    let buckets = s3.list_buckets().await?;
    Ok(store_and_return_json(&state, &key, &buckets))
}

pub async fn get_bucket_summary(
    State(state): State<AppState>,
    Path(bucket): Path<String>,
) -> Result<Json<serde_json::Value>, AppError> {
    let key = cache::summary_key(&state.cache_scope, &bucket);
    if let Some(hit) = cached_json(&state, &key) {
        return Ok(hit);
    }
    let s3 = require_s3(&state)?;
    let summary = s3.bucket_summary(&bucket).await?;
    Ok(store_and_return_json(&state, &key, &summary))
}

pub async fn list_objects(
    State(state): State<AppState>,
    Path(bucket): Path<String>,
    Query(query): Query<ListObjectsQuery>,
) -> Result<Json<serde_json::Value>, AppError> {
    let prefix = query.prefix.as_deref().unwrap_or("");
    let key = cache::list_key(
        &state.cache_scope,
        &bucket,
        prefix,
        query.token.as_deref(),
    );
    if let Some(hit) = cached_json(&state, &key) {
        return Ok(hit);
    }
    let s3 = require_s3(&state)?;
    let result = s3
        .list_objects(&bucket, prefix, query.token.as_deref())
        .await?;
    Ok(store_and_return_json(&state, &key, &result))
}

pub async fn get_object(
    State(state): State<AppState>,
    Path(bucket): Path<String>,
    Query(query): Query<ObjectQuery>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let s3 = require_s3(&state)?;
    if query.key.is_empty() {
        return Err(AppError::BadRequest("missing key parameter".into()));
    }

    let range = headers.get(RANGE).and_then(|v| v.to_str().ok());
    let if_none_match =
        headers.get(IF_NONE_MATCH).and_then(|v| v.to_str().ok());
    let wants_download = query
        .download
        .as_deref()
        .is_some_and(|v| matches!(v, "1" | "true" | "yes"));

    // Image bytes are blob-cached under a versioned key (invalidated only
    // when S3 metadata changes). Auth middleware has already run before
    // this handler, so cached bytes are never served unauthenticated.
    // Non-images and oversized images keep the zero-buffering stream path.
    if state.cache.enabled()
        && let Some(meta) = resolve_meta(&state, &bucket, &query.key).await
        && is_image_content_type(meta.content_type.as_deref())
        && meta.size.is_some_and(|size| {
            size >= 0 && (size as u64) <= image_max_bytes(&state)
        })
    {
        if etag_matches(if_none_match, meta.etag.as_deref()) {
            return not_modified_response(meta.etag.clone());
        }
        let blob_key = cache::blob_key(
            &state.cache_scope,
            "image",
            &bucket,
            &query.key,
            &meta.version,
            "orig",
        );
        if let Some(hit) = state.cache.get_blob(&blob_key) {
            return blob_response(
                Bytes::from(hit.bytes),
                &hit.content_type,
                hit.etag.or(meta.etag.clone()),
                range,
                wants_download,
                &query.key,
            );
        }
        // Miss: fetch the full object once, cache it, then serve (slicing
        // any requested Range from the cached bytes). Partial responses
        // are never stored as if they were the full object.
        let outcome = s3.get_object(&bucket, &query.key, None, None).await?;
        return match outcome {
            GetObjectOutcome::NotModified { etag } => {
                not_modified_response(etag.or(meta.etag.clone()))
            }
            GetObjectOutcome::Ok {
                content_type,
                etag,
                body,
                ..
            } => {
                // Generous ceiling so a stalled S3 body fails (client
                // retries / falls back to the thumbnail) instead of
                // hanging the preview forever; slow 10 MB downloads on a
                // homelab link still fit comfortably.
                let collected = tokio::time::timeout(
                    Duration::from_secs(180),
                    body.collect(),
                )
                .await
                .map_err(|_| {
                    AppError::S3("timed out reading image body from S3".into())
                })?
                .map_err(|e| {
                    AppError::S3(format!("failed reading image body: {e}"))
                })?
                .into_bytes();
                if (collected.len() as u64) <= image_max_bytes(&state) {
                    state.cache.put_blob(
                        &blob_key,
                        &content_type,
                        etag.as_deref().or(meta.etag.as_deref()),
                        &collected,
                    );
                }
                blob_response(
                    collected,
                    &content_type,
                    etag.or(meta.etag.clone()),
                    range,
                    wants_download,
                    &query.key,
                )
            }
        };
    }

    let outcome = s3
        .get_object(&bucket, &query.key, range, if_none_match)
        .await?;

    match outcome {
        GetObjectOutcome::NotModified { etag } => not_modified_response(etag),
        GetObjectOutcome::Ok {
            is_partial,
            content_type,
            content_length,
            etag,
            content_range,
            body,
        } => {
            let status = if is_partial {
                StatusCode::PARTIAL_CONTENT
            } else {
                StatusCode::OK
            };

            let mut builder = Response::builder()
                .status(status)
                .header(CONTENT_TYPE, content_type)
                .header(ACCEPT_RANGES, "bytes")
                .header(CACHE_CONTROL, "private, max-age=3600");

            if let Some(len) = content_length {
                builder = builder.header(CONTENT_LENGTH, len.to_string());
            }
            if let Some(tag) = etag {
                builder = builder.header(ETAG, tag);
            }
            if let Some(cr) = content_range {
                builder = builder.header(CONTENT_RANGE, cr);
            }
            if wants_download {
                builder = builder.header(
                    CONTENT_DISPOSITION,
                    download_disposition(&query.key),
                );
            }

            let stream = ReaderStream::new(body.into_async_read());
            builder
                .body(Body::from_stream(stream))
                .map_err(|e| AppError::Internal(e.to_string()))
        }
    }
}

fn not_modified_response(etag: Option<String>) -> Result<Response, AppError> {
    let mut builder = Response::builder()
        .status(StatusCode::NOT_MODIFIED)
        .header(CACHE_CONTROL, "private, max-age=3600");
    if let Some(tag) = etag {
        builder = builder.header(ETAG, tag);
    }
    builder
        .body(Body::empty())
        .map_err(|e| AppError::Internal(e.to_string()))
}

fn download_disposition(key: &str) -> String {
    let filename = key
        .rsplit('/')
        .next()
        .unwrap_or("download")
        .replace('"', "_");
    format!("attachment; filename=\"{filename}\"")
}

/// Serve full cached/fetched image bytes, honouring a single Range request
/// by slicing. Unparseable or multi-range headers fall back to a full 200
/// (valid HTTP behaviour); unsatisfiable ranges return 416.
fn blob_response(
    bytes: Bytes,
    content_type: &str,
    etag: Option<String>,
    range: Option<&str>,
    wants_download: bool,
    key: &str,
) -> Result<Response, AppError> {
    let total = bytes.len() as u64;
    let (status, slice, content_range) = match range.and_then(parse_range) {
        Some((start, end)) => {
            let (start, end) = resolve_range(start, end, total)
                .ok_or(AppError::RangeNotSatisfiable)?;
            (
                StatusCode::PARTIAL_CONTENT,
                bytes.slice(start as usize..=end as usize),
                Some(format!("bytes {start}-{end}/{total}")),
            )
        }
        None => (StatusCode::OK, bytes, None),
    };

    let mut builder = Response::builder()
        .status(status)
        .header(CONTENT_TYPE, content_type.to_string())
        .header(ACCEPT_RANGES, "bytes")
        .header(CACHE_CONTROL, "private, max-age=3600")
        .header(CONTENT_LENGTH, slice.len().to_string());
    if let Some(tag) = etag {
        builder = builder.header(ETAG, tag);
    }
    if let Some(cr) = content_range {
        builder = builder.header(CONTENT_RANGE, cr);
    }
    if wants_download {
        builder =
            builder.header(CONTENT_DISPOSITION, download_disposition(key));
    }
    builder
        .body(Body::from(slice))
        .map_err(|e| AppError::Internal(e.to_string()))
}

/// Parse a single `bytes=start-end`, `bytes=start-` or `bytes=-suffix`
/// range. Returns `(start, end)` with `None` for the open side; multi-range
/// and malformed headers return `None` (serve full body instead).
fn parse_range(header: &str) -> Option<(Option<u64>, Option<u64>)> {
    let spec = header.trim().strip_prefix("bytes=")?;
    if spec.contains(',') {
        return None;
    }
    let (start, end) = spec.split_once('-')?;
    let parse = |s: &str| -> Option<Option<u64>> {
        let s = s.trim();
        if s.is_empty() {
            Some(None)
        } else {
            s.parse::<u64>().ok().map(Some)
        }
    };
    match (parse(start)?, parse(end)?) {
        (None, None) => None,
        pair => Some(pair),
    }
}

/// Resolve a parsed range against the total length into inclusive bounds.
fn resolve_range(
    start: Option<u64>,
    end: Option<u64>,
    total: u64,
) -> Option<(u64, u64)> {
    if total == 0 {
        return None;
    }
    match (start, end) {
        (Some(start), Some(end)) => {
            if start > end || start >= total {
                None
            } else {
                Some((start, end.min(total - 1)))
            }
        }
        (Some(start), None) => {
            if start >= total {
                None
            } else {
                Some((start, total - 1))
            }
        }
        (None, Some(suffix)) => {
            if suffix == 0 {
                None
            } else {
                Some((total.saturating_sub(suffix), total - 1))
            }
        }
        (None, None) => None,
    }
}

pub async fn get_thumb(
    State(state): State<AppState>,
    Path(bucket): Path<String>,
    Query(query): Query<ThumbQuery>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let s3 = require_s3(&state)?;
    if query.key.is_empty() {
        return Err(AppError::BadRequest("missing key parameter".into()));
    }

    let width = query.w.unwrap_or(400);
    let if_none_match =
        headers.get(IF_NONE_MATCH).and_then(|v| v.to_str().ok());

    let meta = if state.cache.enabled() {
        resolve_meta(&state, &bucket, &query.key)
            .await
            .map(|meta| ThumbMeta {
                version: meta.version,
                etag: meta.etag,
                content_type: meta.content_type,
                size: meta.size,
            })
    } else {
        None
    };

    let outcome = state
        .thumb
        .generate(
            s3,
            state.cache.as_ref(),
            &state.cache_scope,
            image_max_bytes(&state),
            &bucket,
            &query.key,
            width,
            if_none_match,
            meta,
        )
        .await?;

    match outcome {
        ThumbOutcome::NotModified { etag } => {
            let mut builder = Response::builder()
                .status(StatusCode::NOT_MODIFIED)
                .header(CACHE_CONTROL, "private, max-age=86400");
            if let Some(tag) = etag {
                builder = builder.header(ETAG, tag);
            }
            builder
                .body(Body::empty())
                .map_err(|e| AppError::Internal(e.to_string()))
        }
        ThumbOutcome::Ok {
            bytes,
            content_type,
            etag,
        } => {
            let mut builder = Response::builder()
                .status(StatusCode::OK)
                .header(CONTENT_TYPE, content_type)
                .header(CONTENT_LENGTH, bytes.len().to_string())
                .header(CACHE_CONTROL, "private, max-age=86400");
            if let Some(tag) = etag {
                builder = builder.header(ETAG, tag);
            }
            builder
                .body(Body::from(bytes))
                .map_err(|e| AppError::Internal(e.to_string()))
        }
    }
}

/// Drop cached listings, summary, and per-object metadata/blobs affected by
/// a mutation in `bucket`, so the next browse reflects the change immediately.
fn invalidate_bucket_keys(state: &AppState, bucket: &str, keys: &[&str]) {
    state.cache.invalidate_prefix(&cache::list_bucket_prefix(
        &state.cache_scope,
        bucket,
    ));
    state
        .cache
        .invalidate_prefix(&cache::summary_key(&state.cache_scope, bucket));
    for key in keys {
        state.cache.invalidate_prefix(&cache::meta_key(
            &state.cache_scope,
            bucket,
            key,
        ));
        // Drop the object's thumbnail/image blobs across widths and versions.
        // (Versioned keys would orphan them anyway; explicit removal reclaims
        // the space immediately.)
        for kind in ["thumb", "image"] {
            state
                .cache
                .invalidate_blob_prefix(&cache::blob_object_prefix(
                    &state.cache_scope,
                    kind,
                    bucket,
                    key,
                ));
        }
    }
}

fn invalidate_bucket_cache(state: &AppState, bucket: &str, key: &str) {
    invalidate_bucket_keys(state, bucket, &[key]);
}

pub async fn put_object(
    State(state): State<AppState>,
    Path(bucket): Path<String>,
    Query(query): Query<ObjectQuery>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<StatusCode, AppError> {
    if state.config.read_only {
        return Err(AppError::Forbidden("server is in read-only mode".into()));
    }
    if query.key.is_empty() {
        return Err(AppError::BadRequest("missing key parameter".into()));
    }
    let s3 = require_s3(&state)?;
    let content_type = headers.get(CONTENT_TYPE).and_then(|v| v.to_str().ok());
    let body_len = body.len();
    s3.put_object(&bucket, &query.key, content_type, body)
        .await?;
    if body_len >= 4 * 1024 * 1024 {
        memory::reclaim_heap_memory();
    }
    invalidate_bucket_cache(&state, &bucket, &query.key);
    Ok(StatusCode::CREATED)
}

pub async fn delete_object(
    State(state): State<AppState>,
    Path(bucket): Path<String>,
    Query(query): Query<ObjectQuery>,
) -> Result<StatusCode, AppError> {
    if state.config.read_only {
        return Err(AppError::Forbidden("server is in read-only mode".into()));
    }
    if query.key.is_empty() {
        return Err(AppError::BadRequest("missing key parameter".into()));
    }
    let s3 = require_s3(&state)?;
    s3.delete_object(&bucket, &query.key).await?;
    invalidate_bucket_cache(&state, &bucket, &query.key);
    Ok(StatusCode::NO_CONTENT)
}

pub async fn delete_folder(
    State(state): State<AppState>,
    Path(bucket): Path<String>,
    Query(query): Query<FolderQuery>,
) -> Result<StatusCode, AppError> {
    if state.config.read_only {
        return Err(AppError::Forbidden("server is in read-only mode".into()));
    }
    let trimmed = query.prefix.trim_end_matches('/');
    if trimmed.is_empty() {
        return Err(AppError::BadRequest("missing prefix parameter".into()));
    }
    let folder_prefix = format!("{trimmed}/");
    let s3 = require_s3(&state)?;
    let deleted = s3.delete_prefix(&bucket, &folder_prefix).await?;
    let refs: Vec<&str> = deleted.iter().map(String::as_str).collect();
    invalidate_bucket_keys(&state, &bucket, &refs);
    Ok(StatusCode::NO_CONTENT)
}

pub async fn get_meta(
    State(state): State<AppState>,
    Path(bucket): Path<String>,
    Query(query): Query<ObjectQuery>,
) -> Result<Json<serde_json::Value>, AppError> {
    if query.key.is_empty() {
        return Err(AppError::BadRequest("missing key parameter".into()));
    }
    let key = cache::meta_key(&state.cache_scope, &bucket, &query.key);
    if let Some(hit) = cached_json(&state, &key) {
        return Ok(hit);
    }
    let s3 = require_s3(&state)?;
    let meta = s3.head_object(&bucket, &query.key).await?;
    Ok(store_and_return_json(&state, &key, &meta))
}

fn require_s3(state: &AppState) -> Result<&S3Service, AppError> {
    state
        .s3
        .as_ref()
        .ok_or_else(|| AppError::Internal("S3 client not initialized".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn range_parsing_and_resolution() {
        assert_eq!(parse_range("bytes=0-99"), Some((Some(0), Some(99))));
        assert_eq!(parse_range("bytes=100-"), Some((Some(100), None)));
        assert_eq!(parse_range("bytes=-50"), Some((None, Some(50))));
        assert_eq!(parse_range("bytes=0-1,5-6"), None);
        assert_eq!(parse_range("items=0-1"), None);
        assert_eq!(parse_range("bytes=-"), None);

        assert_eq!(resolve_range(Some(0), Some(99), 1000), Some((0, 99)));
        assert_eq!(
            resolve_range(Some(900), Some(9999), 1000),
            Some((900, 999))
        );
        assert_eq!(resolve_range(Some(1000), None, 1000), None);
        assert_eq!(resolve_range(Some(5), Some(4), 1000), None);
        assert_eq!(resolve_range(None, Some(50), 1000), Some((950, 999)));
        assert_eq!(resolve_range(None, Some(5000), 1000), Some((0, 999)));
        assert_eq!(resolve_range(None, Some(0), 1000), None);
        assert_eq!(resolve_range(Some(0), None, 0), None);
    }

    #[tokio::test]
    async fn index_is_served_no_cache() {
        let res = index().await.into_response();
        assert_eq!(res.headers().get(CACHE_CONTROL).unwrap(), "no-cache");
    }

    #[test]
    fn index_contains_thumb_loader_wiring() {
        // Regression: grid thumbnails use data-thumb-src and are observed
        // by IntersectionObserver before assigning src.
        assert!(
            INDEX_HTML.contains("data-thumb-src"),
            "bundle must emit data-thumb-src attributes for lazy thumbnails"
        );
        assert!(
            INDEX_HTML.contains("IntersectionObserver"),
            "bundle must include IntersectionObserver thumbnail loader"
        );
    }

    #[test]
    fn image_content_type_detection() {
        assert!(is_image_content_type(Some("image/jpeg")));
        assert!(is_image_content_type(Some("Image/PNG")));
        assert!(!is_image_content_type(Some("video/mp4")));
        assert!(!is_image_content_type(None));
    }
}
