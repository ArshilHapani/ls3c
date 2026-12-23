use std::{net::SocketAddr, sync::Arc};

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
    s3::{BucketInfo, GetObjectOutcome, S3Service},
    thumb::{ThumbOutcome, ThumbService},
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
pub struct ThumbQuery {
    pub key: String,
    pub w: Option<u32>,
}

pub async fn index() -> Html<&'static str> {
    Html(INDEX_HTML)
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
fn cached_json(
    state: &AppState,
    key: &str,
) -> Option<Json<serde_json::Value>> {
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
        return Ok(Json(
            serde_json::to_value(&buckets).unwrap_or_default(),
        ));
    }
    let key = cache::buckets_key(&state.cache_scope);
    if let Some(hit) = cached_json(&state, &key) {
        return Ok(hit);
    }
    let s3 = require_s3(&state)?;
    let buckets = s3.list_buckets().await?;
    Ok(store_and_return_json(&state, &key, &buckets))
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

    let outcome = s3
        .get_object(&bucket, &query.key, range, if_none_match)
        .await?;

    match outcome {
        GetObjectOutcome::NotModified { etag } => {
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
            let wants_download = query
                .download
                .as_deref()
                .is_some_and(|v| matches!(v, "1" | "true" | "yes"));
            if wants_download {
                let filename = query
                    .key
                    .rsplit('/')
                    .next()
                    .unwrap_or("download")
                    .replace('"', "_");
                builder = builder.header(
                    CONTENT_DISPOSITION,
                    format!("attachment; filename=\"{filename}\""),
                );
            }

            let stream = ReaderStream::new(body.into_async_read());
            builder
                .body(Body::from_stream(stream))
                .map_err(|e| AppError::Internal(e.to_string()))
        }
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

    let outcome = state
        .thumb
        .generate(s3, &bucket, &query.key, width, if_none_match)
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

/// Drop cached listings/metadata affected by a mutation in `bucket`, so the
/// next browse reflects the change immediately instead of after the TTL.
fn invalidate_bucket_cache(state: &AppState, bucket: &str, key: &str) {
    state.cache.invalidate_prefix(&cache::list_bucket_prefix(
        &state.cache_scope,
        bucket,
    ));
    state
        .cache
        .invalidate_prefix(&cache::meta_key(&state.cache_scope, bucket, key));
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
    s3.put_object(&bucket, &query.key, content_type, body)
        .await?;
    state.thumb.invalidate(&bucket, &query.key);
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
    state.thumb.invalidate(&bucket, &query.key);
    invalidate_bucket_cache(&state, &bucket, &query.key);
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
