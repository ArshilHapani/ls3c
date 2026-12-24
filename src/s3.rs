use std::{collections::BTreeMap, time::Duration};

use aws_config::BehaviorVersion;
use aws_credential_types::Credentials;
use aws_sdk_s3::{
    Client,
    config::{Builder as S3ConfigBuilder, Region, timeout::TimeoutConfig},
    error::SdkError,
    operation::get_object::GetObjectError,
    primitives::ByteStream,
    types::{Delete, ObjectIdentifier},
};
use bytes::Bytes;
use serde::Serialize;

use crate::{config::Config, error::AppError};

#[derive(Clone)]
pub struct S3Service {
    client: Client,
}

#[derive(Debug, Serialize)]
pub struct BucketInfo {
    pub name: String,
    pub creation_date: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct BucketSummary {
    pub bucket: String,
    pub object_count: u64,
    pub total_bytes: i64,
    pub truncated: bool,
}

#[derive(Debug, Serialize)]
pub struct ObjectItem {
    pub key: String,
    pub name: String,
    pub size: i64,
    pub last_modified: Option<String>,
    pub etag: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ListObjectsResult {
    pub bucket: String,
    pub prefix: String,
    pub folders: Vec<String>,
    pub files: Vec<ObjectItem>,
    pub next_token: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ObjectMetadata {
    pub bucket: String,
    pub key: String,
    pub content_type: Option<String>,
    pub content_length: Option<i64>,
    pub last_modified: Option<String>,
    pub etag: Option<String>,
    pub storage_class: Option<String>,
    pub metadata: BTreeMap<String, String>,
}

pub enum GetObjectOutcome {
    NotModified {
        etag: Option<String>,
    },
    Ok {
        is_partial: bool,
        content_type: String,
        content_length: Option<i64>,
        etag: Option<String>,
        content_range: Option<String>,
        body: ByteStream,
    },
}

impl S3Service {
    pub async fn from_config(cfg: &Config) -> Self {
        let region = Region::new(cfg.s3_region.clone());
        let shared = aws_config::defaults(BehaviorVersion::latest())
            .region(region.clone())
            .load()
            .await;

        let mut builder = S3ConfigBuilder::from(&shared)
            .region(region)
            .force_path_style(cfg.s3_force_path_style)
            // Explicit, generous timeouts: fail fast on a dead endpoint
            // (connect/first-byte) so the client can retry, but never cut
            // off a slow multi-MB image download mid-body — the total
            // operation timeout is disabled for that reason, and body
            // collection has its own ceiling in the handlers.
            .timeout_config(
                TimeoutConfig::builder()
                    .connect_timeout(Duration::from_secs(5))
                    .read_timeout(Duration::from_secs(60))
                    .operation_attempt_timeout(Duration::from_secs(180))
                    .disable_operation_timeout()
                    .build(),
            );

        if let (Some(key), Some(secret)) =
            (&cfg.s3_access_key, &cfg.s3_access_secret)
        {
            let creds = Credentials::new(
                key.clone(),
                secret.clone(),
                None,
                None,
                "ls3c-env",
            );
            builder = builder.credentials_provider(creds);
        }

        if let Some(endpoint) = &cfg.s3_endpoint {
            builder = builder.endpoint_url(endpoint.clone());
        }

        let client = Client::from_conf(builder.build());
        Self { client }
    }

    pub async fn list_buckets(&self) -> Result<Vec<BucketInfo>, AppError> {
        let resp = self
            .client
            .list_buckets()
            .send()
            .await
            .map_err(|e| map_sdk_error("list_buckets", e))?;

        let buckets = resp
            .buckets()
            .iter()
            .filter_map(|b| {
                let name = b.name()?.to_string();
                let creation_date = b.creation_date().map(|d| d.to_string());
                Some(BucketInfo {
                    name,
                    creation_date,
                })
            })
            .collect();

        Ok(buckets)
    }

    pub async fn list_objects(
        &self,
        bucket: &str,
        prefix: &str,
        token: Option<&str>,
    ) -> Result<ListObjectsResult, AppError> {
        let mut req =
            self.client.list_objects_v2().bucket(bucket).delimiter("/");

        if !prefix.is_empty() {
            req = req.prefix(prefix);
        }
        if let Some(t) = token.filter(|s| !s.is_empty()) {
            req = req.continuation_token(t);
        }

        let resp = req
            .send()
            .await
            .map_err(|e| map_sdk_error("list_objects_v2", e))?;

        let folders = resp
            .common_prefixes()
            .iter()
            .filter_map(|cp| cp.prefix().map(str::to_string))
            .collect();

        let files = resp
            .contents()
            .iter()
            .filter_map(|obj| {
                let key = obj.key()?;
                if key == prefix || key.ends_with('/') {
                    return None;
                }
                let name = key.strip_prefix(prefix).unwrap_or(key).to_string();
                Some(ObjectItem {
                    key: key.to_string(),
                    name,
                    size: obj.size().unwrap_or(0),
                    last_modified: obj.last_modified().map(|d| d.to_string()),
                    etag: obj.e_tag().map(str::to_string),
                })
            })
            .collect();

        Ok(ListObjectsResult {
            bucket: bucket.to_string(),
            prefix: prefix.to_string(),
            folders,
            files,
            next_token: resp.next_continuation_token().map(str::to_string),
        })
    }

    pub async fn get_object(
        &self,
        bucket: &str,
        key: &str,
        range: Option<&str>,
        if_none_match: Option<&str>,
    ) -> Result<GetObjectOutcome, AppError> {
        let mut req = self.client.get_object().bucket(bucket).key(key);

        if let Some(r) = range {
            req = req.range(r);
        }
        if let Some(etag) = if_none_match {
            req = req.if_none_match(etag);
        }

        let resp = match req.send().await {
            Ok(r) => r,
            Err(SdkError::ServiceError(ctx)) => {
                let code = ctx.raw().status().as_u16();
                if code == 304 {
                    let etag =
                        ctx.raw().headers().get("etag").map(str::to_string);
                    return Ok(GetObjectOutcome::NotModified { etag });
                }
                if code == 416 {
                    return Err(AppError::RangeNotSatisfiable);
                }
                if code == 404
                    || matches!(ctx.err(), GetObjectError::NoSuchKey(_))
                {
                    return Err(AppError::NotFound(key.to_string()));
                }
                return Err(AppError::S3(format!(
                    "get_object failed ({code}): {}",
                    ctx.err()
                )));
            }
            Err(e) => return Err(map_sdk_error("get_object", e)),
        };

        let is_partial = resp.content_range().is_some();
        let content_type = resp
            .content_type()
            .unwrap_or("application/octet-stream")
            .to_string();

        Ok(GetObjectOutcome::Ok {
            is_partial,
            content_type,
            content_length: resp.content_length(),
            etag: resp.e_tag().map(str::to_string),
            content_range: resp.content_range().map(str::to_string),
            body: resp.body,
        })
    }

    pub async fn put_object(
        &self,
        bucket: &str,
        key: &str,
        content_type: Option<&str>,
        data: Bytes,
    ) -> Result<(), AppError> {
        let mut req = self
            .client
            .put_object()
            .bucket(bucket)
            .key(key)
            .body(ByteStream::from(data));
        if let Some(ct) = content_type {
            req = req.content_type(ct);
        }
        req.send()
            .await
            .map_err(|e| map_sdk_error("put_object", e))?;
        Ok(())
    }

    pub async fn delete_object(
        &self,
        bucket: &str,
        key: &str,
    ) -> Result<(), AppError> {
        self.client
            .delete_object()
            .bucket(bucket)
            .key(key)
            .send()
            .await
            .map_err(|e| map_sdk_error("delete_object", e))?;
        Ok(())
    }

    /// Recursively delete all objects under `prefix` (including any folder
    /// marker object) in batches of 1000, returning the deleted keys.
    pub async fn delete_prefix(
        &self,
        bucket: &str,
        prefix: &str,
    ) -> Result<Vec<String>, AppError> {
        let mut keys = Vec::new();
        let mut token: Option<String> = None;

        loop {
            let mut req =
                self.client.list_objects_v2().bucket(bucket).prefix(prefix);
            if let Some(t) = token.as_deref() {
                req = req.continuation_token(t);
            }
            let resp = req
                .send()
                .await
                .map_err(|e| map_sdk_error("list_objects_v2", e))?;

            for obj in resp.contents() {
                if let Some(k) = obj.key() {
                    keys.push(k.to_string());
                }
            }

            if resp.is_truncated() == Some(true) {
                token = resp.next_continuation_token().map(str::to_string);
                if token.is_none() {
                    break;
                }
            } else {
                break;
            }
        }

        for chunk in keys.chunks(1000) {
            let objects: Vec<ObjectIdentifier> = chunk
                .iter()
                .map(|k| ObjectIdentifier::builder().key(k).build())
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| AppError::Internal(e.to_string()))?;

            let delete = Delete::builder()
                .set_objects(Some(objects))
                .quiet(true)
                .build()
                .map_err(|e| AppError::Internal(e.to_string()))?;

            let resp = self
                .client
                .delete_objects()
                .bucket(bucket)
                .delete(delete)
                .send()
                .await
                .map_err(|e| map_sdk_error("delete_objects", e))?;

            if !resp.errors().is_empty() {
                let first = &resp.errors()[0];
                return Err(AppError::S3(format!(
                    "delete_objects failed for {}: {}",
                    first.key().unwrap_or("<unknown>"),
                    first.message().unwrap_or("unknown error")
                )));
            }
        }

        Ok(keys)
    }

    /// Compute object count and total storage bytes for `bucket` by paginating
    /// `list_objects_v2` (capped at 100 pages / ~100k objects so huge buckets
    /// cannot hang the home page).
    pub async fn bucket_summary(
        &self,
        bucket: &str,
    ) -> Result<BucketSummary, AppError> {
        const MAX_PAGES: usize = 100;
        let mut object_count: u64 = 0;
        let mut total_bytes: i64 = 0;
        let mut truncated = false;
        let mut token: Option<String> = None;

        for page in 0..MAX_PAGES {
            let mut req = self.client.list_objects_v2().bucket(bucket);
            if let Some(t) = token.as_deref() {
                req = req.continuation_token(t);
            }
            let resp = req
                .send()
                .await
                .map_err(|e| map_sdk_error("list_objects_v2", e))?;

            for obj in resp.contents() {
                let Some(key) = obj.key() else {
                    continue;
                };
                if key.ends_with('/') && obj.size().unwrap_or(0) == 0 {
                    continue;
                }
                object_count += 1;
                total_bytes += obj.size().unwrap_or(0);
            }

            if resp.is_truncated() == Some(true) {
                if page + 1 >= MAX_PAGES {
                    truncated = true;
                    break;
                }
                token = resp.next_continuation_token().map(str::to_string);
                if token.is_none() {
                    break;
                }
            } else {
                break;
            }
        }

        Ok(BucketSummary {
            bucket: bucket.to_string(),
            object_count,
            total_bytes,
            truncated,
        })
    }

    pub async fn head_object(
        &self,
        bucket: &str,
        key: &str,
    ) -> Result<ObjectMetadata, AppError> {
        let resp = self
            .client
            .head_object()
            .bucket(bucket)
            .key(key)
            .send()
            .await
            .map_err(|e| map_sdk_error("head_object", e))?;

        let metadata = resp
            .metadata()
            .map(|m| {
                m.iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect::<BTreeMap<_, _>>()
            })
            .unwrap_or_default();

        Ok(ObjectMetadata {
            bucket: bucket.to_string(),
            key: key.to_string(),
            content_type: resp.content_type().map(str::to_string),
            content_length: resp.content_length(),
            last_modified: resp.last_modified().map(|d| d.to_string()),
            etag: resp.e_tag().map(str::to_string),
            storage_class: resp.storage_class().map(|s| s.as_str().to_string()),
            metadata,
        })
    }
}

fn map_sdk_error<E>(op: &str, err: SdkError<E>) -> AppError
where
    E: std::error::Error + Send + Sync + 'static,
{
    if let SdkError::ServiceError(ctx) = &err {
        let status = ctx.raw().status().as_u16();
        if status == 404 {
            return AppError::NotFound(
                "bucket or object not found".to_string(),
            );
        }
        let body = ctx
            .raw()
            .body()
            .bytes()
            .map(|b| String::from_utf8_lossy(b).into_owned())
            .unwrap_or_default();
        let detail = aws_sdk_s3::error::DisplayErrorContext(&err);
        return AppError::S3(format!(
            "{op} failed (HTTP {status}): {detail} {body}"
        ));
    }
    let detail = aws_sdk_s3::error::DisplayErrorContext(&err);
    AppError::S3(format!("{op} failed: {detail}"))
}
