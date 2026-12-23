use std::{io::Cursor, sync::Arc};

use bytes::Bytes;
use image::{codecs::jpeg::JpegEncoder, imageops::FilterType};
use tokio::sync::Semaphore;

use crate::{
    cache::{self, CacheStore},
    error::AppError,
    s3::{GetObjectOutcome, S3Service},
};

const MAX_SOURCE_BYTES: usize = 50 * 1024 * 1024;
const MIN_WIDTH: u32 = 64;
const MAX_WIDTH: u32 = 1200;

/// Current S3 metadata for the source object, resolved by the handler
/// (through the TTL metadata cache) before thumbnail serving. The version
/// identity is what keys the persistent thumbnail blob: unchanged metadata
/// serves cached bytes with no TTL, changed metadata misses and refetches.
pub struct ThumbMeta {
    pub version: String,
    pub etag: Option<String>,
    pub content_type: Option<String>,
    pub size: Option<i64>,
}

#[derive(Clone)]
pub struct ThumbService {
    semaphore: Arc<Semaphore>,
}

pub enum ThumbOutcome {
    NotModified {
        etag: Option<String>,
    },
    Ok {
        bytes: Bytes,
        content_type: String,
        etag: Option<String>,
    },
}

impl ThumbService {
    pub fn new(concurrency: usize) -> Self {
        Self {
            semaphore: Arc::new(Semaphore::new(concurrency.max(1))),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn generate(
        &self,
        s3: &S3Service,
        cache: &dyn CacheStore,
        scope: &str,
        image_max_bytes: u64,
        bucket: &str,
        key: &str,
        width: u32,
        if_none_match: Option<&str>,
        meta: Option<ThumbMeta>,
    ) -> Result<ThumbOutcome, AppError> {
        let clamped_w = width.clamp(MIN_WIDTH, MAX_WIDTH);
        let variant = clamped_w.to_string();

        // Persistent blob cache: keyed by object version, so a hit means
        // the S3 metadata is unchanged and bytes never expire by TTL.
        if let Some(meta) = &meta {
            let thumb_key = cache::blob_key(
                scope,
                "thumb",
                bucket,
                key,
                &meta.version,
                &variant,
            );
            if let Some(hit) = cache.get_blob(&thumb_key) {
                if etag_matches(if_none_match, hit.etag.as_deref()) {
                    return Ok(ThumbOutcome::NotModified { etag: hit.etag });
                }
                return Ok(ThumbOutcome::Ok {
                    bytes: Bytes::from(hit.bytes),
                    content_type: hit.content_type,
                    etag: hit.etag,
                });
            }
        }

        let raw_if_none_match =
            if_none_match.map(|val| strip_thumb_etag_suffix(val, clamped_w));

        let _permit = self.semaphore.acquire().await.map_err(|_| {
            AppError::Internal("thumbnail semaphore closed".into())
        })?;

        // Reuse cached full-image bytes as the resize source when present,
        // avoiding an S3 GET entirely.
        let cached_source = meta.as_ref().and_then(|meta| {
            cache.get_blob(&cache::blob_key(
                scope,
                "image",
                bucket,
                key,
                &meta.version,
                "orig",
            ))
        });

        let (etag, source_bytes, source_content_type) = if let Some(source) =
            cached_source
        {
            (
                meta.as_ref().and_then(|m| m.etag.clone()),
                Bytes::from(source.bytes),
                Some(source.content_type),
            )
        } else {
            let outcome = s3
                .get_object(
                    bucket,
                    key,
                    None,
                    // Only forward the conditional request when we have
                    // no version metadata to validate against; with
                    // metadata, a blob miss means we need the bytes.
                    if meta.is_none() {
                        raw_if_none_match.as_deref()
                    } else {
                        None
                    },
                )
                .await?;

            let (etag, content_length, content_type, body) = match outcome {
                GetObjectOutcome::NotModified { etag } => {
                    return Ok(ThumbOutcome::NotModified {
                        etag: etag.map(|e| format_thumb_etag(&e, clamped_w)),
                    });
                }
                GetObjectOutcome::Ok {
                    etag,
                    content_length,
                    content_type,
                    body,
                    ..
                } => (etag, content_length, content_type, body),
            };

            if let Some(len) = content_length
                && len as usize > MAX_SOURCE_BYTES
            {
                return Err(AppError::BadRequest(
                    "image exceeds maximum thumbnail source size".into(),
                ));
            }

            let collected = body
                .collect()
                .await
                .map_err(|e| {
                    AppError::S3(format!("failed reading image body: {e}"))
                })?
                .into_bytes();

            if collected.len() > MAX_SOURCE_BYTES {
                return Err(AppError::BadRequest(
                    "image exceeds maximum thumbnail source size".into(),
                ));
            }

            (etag, collected, Some(content_type))
        };

        // Cache the full image too when it fits the per-object cap, so the
        // viewer and other thumbnail widths skip S3 next time.
        if let Some(meta) = &meta
            && (source_bytes.len() as u64) <= image_max_bytes
        {
            cache.put_blob(
                &cache::blob_key(
                    scope,
                    "image",
                    bucket,
                    key,
                    &meta.version,
                    "orig",
                ),
                source_content_type
                    .as_deref()
                    .or(meta.content_type.as_deref())
                    .unwrap_or("application/octet-stream"),
                meta.etag.as_deref(),
                &source_bytes,
            );
        }

        let encoded = tokio::task::spawn_blocking(move || {
            resize_to_webp_or_jpeg(&source_bytes, clamped_w)
        })
        .await
        .map_err(|e| {
            AppError::Internal(format!("thumbnail task failed: {e}"))
        })??;

        let thumb_etag =
            etag.as_deref().map(|e| format_thumb_etag(e, clamped_w));

        if let Some(meta) = &meta {
            cache.put_blob(
                &cache::blob_key(
                    scope,
                    "thumb",
                    bucket,
                    key,
                    &meta.version,
                    &variant,
                ),
                encoded.1,
                thumb_etag.as_deref(),
                &encoded.0,
            );
        }

        if etag_matches(if_none_match, thumb_etag.as_deref()) {
            return Ok(ThumbOutcome::NotModified { etag: thumb_etag });
        }

        Ok(ThumbOutcome::Ok {
            bytes: encoded.0,
            content_type: encoded.1.to_string(),
            etag: thumb_etag,
        })
    }
}

/// Whether an `If-None-Match` header value matches `etag` (exact, list, or
/// `*` forms; weak validators compared by opaque tag).
pub fn etag_matches(if_none_match: Option<&str>, etag: Option<&str>) -> bool {
    let (Some(header), Some(tag)) = (if_none_match, etag) else {
        return false;
    };
    let tag = tag.trim().trim_start_matches("W/").trim();
    header.split(',').any(|candidate| {
        let candidate = candidate.trim();
        candidate == "*" || candidate.trim_start_matches("W/").trim() == tag
    })
}

pub fn resize_to_webp_or_jpeg(
    raw: &[u8],
    max_width: u32,
) -> Result<(Bytes, &'static str), AppError> {
    let img = image::load_from_memory(raw)
        .map_err(|e| AppError::BadRequest(format!("invalid image: {e}")))?;

    let (w, h) = (img.width(), img.height());
    let resized = if w > max_width {
        let new_h = ((h as f64) * (max_width as f64 / w as f64))
            .round()
            .max(1.0) as u32;
        img.resize(max_width, new_h, FilterType::Triangle)
    } else {
        img
    };

    let mut jpeg_out = Cursor::new(Vec::new());
    let mut encoder = JpegEncoder::new_with_quality(&mut jpeg_out, 75);
    encoder
        .encode_image(&resized.to_rgb8())
        .map_err(|e| AppError::Internal(format!("encode thumbnail: {e}")))?;
    Ok((Bytes::from(jpeg_out.into_inner()), "image/jpeg"))
}

fn format_thumb_etag(raw_etag: &str, width: u32) -> String {
    let trimmed = raw_etag.trim_matches('"');
    format!("\"{trimmed}-w{width}\"")
}

fn strip_thumb_etag_suffix(header_val: &str, width: u32) -> String {
    let suffix = format!("-w{width}");
    let trimmed = header_val.trim().trim_matches('"');
    let base = trimmed.strip_suffix(&suffix).unwrap_or(trimmed);
    format!("\"{base}\"")
}

#[cfg(test)]
mod tests {
    use image::{ImageBuffer, ImageFormat, Rgba};

    use super::*;

    #[test]
    fn resizes_wide_image_preserving_aspect_ratio() {
        let img: ImageBuffer<Rgba<u8>, Vec<u8>> =
            ImageBuffer::from_pixel(800, 400, Rgba([20, 120, 220, 255]));
        let mut png_bytes = Cursor::new(Vec::new());
        img.write_to(&mut png_bytes, ImageFormat::Png).unwrap();

        let (bytes, mime) =
            resize_to_webp_or_jpeg(&png_bytes.into_inner(), 400).unwrap();
        assert_eq!(mime, "image/jpeg");

        let decoded = image::load_from_memory(&bytes).unwrap();
        assert_eq!(decoded.width(), 400);
        assert_eq!(decoded.height(), 200);
    }

    #[test]
    fn etag_suffix_round_trip() {
        let formatted = format_thumb_etag("\"abc123\"", 400);
        assert_eq!(formatted, "\"abc123-w400\"");
        assert_eq!(strip_thumb_etag_suffix(&formatted, 400), "\"abc123\"");
    }

    #[test]
    fn etag_matches_exact_list_and_star() {
        assert!(etag_matches(Some("\"abc-w400\""), Some("\"abc-w400\"")));
        assert!(etag_matches(
            Some("\"other\", \"abc-w400\""),
            Some("\"abc-w400\"")
        ));
        assert!(etag_matches(Some("*"), Some("\"abc\"")));
        assert!(etag_matches(Some("W/\"abc\""), Some("\"abc\"")));
        assert!(!etag_matches(Some("\"abc-w128\""), Some("\"abc-w400\"")));
        assert!(!etag_matches(None, Some("\"abc\"")));
        assert!(!etag_matches(Some("\"abc\""), None));
    }
}
