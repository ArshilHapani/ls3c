use std::{
    collections::HashMap,
    io::Cursor,
    sync::{Arc, Mutex, Weak},
    time::Duration,
};

use bytes::Bytes;
use image::{
    DynamicImage, ImageReader, Limits, codecs::jpeg::JpegEncoder,
    imageops::FilterType,
};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard, Semaphore};

use crate::{
    cache::{self, CacheStore},
    error::AppError,
    s3::{GetObjectOutcome, S3Service},
};

const MAX_SOURCE_BYTES: usize = 50 * 1024 * 1024;
const MAX_DECODE_ALLOC_BYTES: u64 = 256 * 1024 * 1024;
const MIN_WIDTH: u32 = 64;
const MAX_WIDTH: u32 = 1200;
/// Widths at or above this are lightbox previews, not grid thumbnails.
/// Previews get their own decode slot so clicking an image never queues
/// behind a whole grid of thumbnail generations.
const PREVIEW_MIN_WIDTH: u32 = 800;
/// Generous ceiling for downloading one source image from S3. A stalled
/// body must fail (and let the client retry) instead of holding a fetch
/// slot and a browser connection forever; 10 MB over a slow homelab link
/// still fits comfortably.
const SOURCE_FETCH_TIMEOUT: Duration = Duration::from_secs(120);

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

/// Per-key async locks used to coalesce duplicate in-flight thumbnail
/// requests (same object + width + version). The first request generates
/// and fills the blob cache; duplicates wait on the key lock, then hit the
/// cache on re-check instead of re-downloading and re-decoding the same
/// multi-MB source. Entries are weak references, pruned opportunistically,
/// so the map cannot grow without bound.
#[derive(Default)]
struct KeyedLocks {
    locks: Mutex<HashMap<String, Weak<AsyncMutex<()>>>>,
}

impl KeyedLocks {
    async fn lock(&self, key: &str) -> OwnedMutexGuard<()> {
        let mutex = {
            let mut locks = self.locks.lock().unwrap();
            if locks.len() > 1024 {
                locks.retain(|_, weak| weak.strong_count() > 0);
            }
            match locks.get(key).and_then(Weak::upgrade) {
                Some(existing) => existing,
                None => {
                    let fresh = Arc::new(AsyncMutex::new(()));
                    locks.insert(key.to_string(), Arc::downgrade(&fresh));
                    fresh
                }
            }
        };
        mutex.lock_owned().await
    }
}

#[derive(Clone)]
pub struct ThumbService {
    /// CPU-bound decode/resize slots for grid thumbnails.
    decode_semaphore: Arc<Semaphore>,
    /// Dedicated decode slot for lightbox previews (width >= 800).
    preview_semaphore: Arc<Semaphore>,
    /// Bandwidth-bound source download slots, bounded separately so a
    /// decode slot is never held across a multi-MB S3 download (that
    /// serialised whole grids behind `THUMB_CONCURRENCY` and requests
    /// queued long enough for browsers/proxies to give up).
    fetch_semaphore: Arc<Semaphore>,
    inflight: Arc<KeyedLocks>,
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
    pub fn new(concurrency: usize, fetch_concurrency: usize) -> Self {
        Self {
            decode_semaphore: Arc::new(Semaphore::new(concurrency.max(1))),
            preview_semaphore: Arc::new(Semaphore::new(1)),
            fetch_semaphore: Arc::new(Semaphore::new(fetch_concurrency.max(1))),
            inflight: Arc::new(KeyedLocks::default()),
        }
    }

    fn decode_semaphore_for(&self, width: u32) -> &Arc<Semaphore> {
        if width >= PREVIEW_MIN_WIDTH {
            &self.preview_semaphore
        } else {
            &self.decode_semaphore
        }
    }

    /// Serve from the persistent blob cache if present. Keyed by object
    /// version, so a hit means S3 metadata is unchanged and bytes never
    /// expire by TTL.
    fn cached_outcome(
        cache: &dyn CacheStore,
        thumb_key: Option<&str>,
        if_none_match: Option<&str>,
    ) -> Option<ThumbOutcome> {
        let hit = cache.get_blob(thumb_key?)?;
        if etag_matches(if_none_match, hit.etag.as_deref()) {
            return Some(ThumbOutcome::NotModified { etag: hit.etag });
        }
        Some(ThumbOutcome::Ok {
            bytes: Bytes::from(hit.bytes),
            content_type: hit.content_type,
            etag: hit.etag,
        })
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
        let thumb_key = meta.as_ref().map(|meta| {
            cache::blob_key(
                scope,
                "thumb",
                bucket,
                key,
                &meta.version,
                &variant,
            )
        });

        if let Some(outcome) =
            Self::cached_outcome(cache, thumb_key.as_deref(), if_none_match)
        {
            return Ok(outcome);
        }

        // Coalesce duplicates: grid re-renders, retries and a preview of
        // an already-generating thumbnail all wait here, then re-check
        // the cache instead of stampeding S3 with the same download.
        let lock_key = thumb_key
            .clone()
            .unwrap_or_else(|| format!("{bucket}\0{key}\0{variant}"));
        let _key_guard = self.inflight.lock(&lock_key).await;

        if let Some(outcome) =
            Self::cached_outcome(cache, thumb_key.as_deref(), if_none_match)
        {
            return Ok(outcome);
        }

        let raw_if_none_match =
            if_none_match.map(|val| strip_thumb_etag_suffix(val, clamped_w));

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
            // Download under the fetch semaphore only; the decode slot is
            // taken later, once bytes are in hand.
            let _fetch_permit =
                self.fetch_semaphore.acquire().await.map_err(|_| {
                    AppError::Internal(
                        "thumbnail fetch semaphore closed".into(),
                    )
                })?;

            // Another width may have filled the image cache while this
            // request waited for a fetch slot.
            let refilled = meta.as_ref().and_then(|meta| {
                cache.get_blob(&cache::blob_key(
                    scope,
                    "image",
                    bucket,
                    key,
                    &meta.version,
                    "orig",
                ))
            });
            if let Some(source) = refilled {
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
                            etag: etag
                                .map(|e| format_thumb_etag(&e, clamped_w)),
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

                let collected =
                    tokio::time::timeout(SOURCE_FETCH_TIMEOUT, body.collect())
                        .await
                        .map_err(|_| {
                            AppError::S3(
                                "timed out reading image body from S3".into(),
                            )
                        })?
                        .map_err(|e| {
                            AppError::S3(format!(
                                "failed reading image body: {e}"
                            ))
                        })?
                        .into_bytes();

                if collected.len() > MAX_SOURCE_BYTES {
                    return Err(AppError::BadRequest(
                        "image exceeds maximum thumbnail source size".into(),
                    ));
                }

                (etag, collected, Some(content_type))
            }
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

        // Decode/resize is the CPU-bound step; only now take a decode
        // slot (previews have their own, so they never queue behind a
        // grid). Failures are returned as errors and never cached.
        let _decode_permit = self
            .decode_semaphore_for(clamped_w)
            .acquire()
            .await
            .map_err(|_| {
                AppError::Internal("thumbnail semaphore closed".into())
            })?;

        let encoded = tokio::task::spawn_blocking(move || {
            decode_and_resize(source_bytes, clamped_w)
        })
        .await
        .map_err(|e| {
            AppError::Internal(format!("thumbnail task failed: {e}"))
        })??;

        let thumb_etag =
            etag.as_deref().map(|e| format_thumb_etag(e, clamped_w));

        if let (Some(meta), Some(thumb_key)) = (&meta, &thumb_key) {
            let _ = meta;
            cache.put_blob(
                thumb_key,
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

#[cfg(test)]
pub fn resize_to_webp_or_jpeg(
    raw: &[u8],
    max_width: u32,
) -> Result<(Bytes, &'static str), AppError> {
    let img = decode_image(raw)?;
    encode_resized_jpeg(img, max_width)
}

fn decode_and_resize(
    raw: Bytes,
    max_width: u32,
) -> Result<(Bytes, &'static str), AppError> {
    let img = decode_image(&raw)?;
    // Release compressed source buffer before resizing/encoding.
    drop(raw);
    let out = encode_resized_jpeg(img, max_width);
    reclaim_heap_memory();
    out
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn reclaim_heap_memory() {
    unsafe extern "C" {
        fn malloc_trim(pad: usize) -> i32;
    }
    // SAFETY: malloc_trim(0) is thread-safe in glibc and releases unused
    // heap pages back to the OS kernel via madvise(MADV_DONTNEED).
    unsafe {
        let _ = malloc_trim(0);
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn reclaim_heap_memory() {}

fn decode_image(raw: &[u8]) -> Result<image::DynamicImage, AppError> {
    let mut reader =
        ImageReader::new(Cursor::new(raw))
            .with_guessed_format()
            .map_err(|e| AppError::BadRequest(format!("invalid image: {e}")))?;

    let mut limits = Limits::default();
    limits.max_alloc = Some(MAX_DECODE_ALLOC_BYTES);
    reader.limits(limits);

    reader
        .decode()
        .map_err(|e| AppError::BadRequest(format!("invalid image: {e}")))
}

fn encode_resized_jpeg(
    img: image::DynamicImage,
    max_width: u32,
) -> Result<(Bytes, &'static str), AppError> {
    let (w, h) = (img.width(), img.height());
    let resized = if w > max_width {
        let new_h = ((h as f64) * (max_width as f64 / w as f64))
            .round()
            .max(1.0) as u32;
        if w > max_width.saturating_mul(2) {
            // Large downscale (multi-MB camera/generated PNG -> grid
            // thumbnail): `thumbnail` uses a fast box filter and is far
            // cheaper than Triangle resampling every source pixel, which
            // was a major part of grid thumbnail latency.
            img.thumbnail(max_width, new_h)
        } else {
            img.resize(max_width, new_h, FilterType::Triangle)
        }
    } else {
        img
    };

    let mut jpeg_out = Cursor::new(Vec::new());
    let mut encoder = JpegEncoder::new_with_quality(&mut jpeg_out, 75);
    // Avoid an extra full-frame copy when already RGB8.
    let encode_result = match &resized {
        DynamicImage::ImageRgb8(buf) => encoder.encode_image(buf),
        other => encoder.encode_image(&other.to_rgb8()),
    };
    encode_result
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

    #[tokio::test]
    async fn keyed_locks_coalesce_same_key_but_not_others() {
        let locks = Arc::new(KeyedLocks::default());
        let first = locks.lock("same").await;

        // A duplicate for the same key must wait for the first holder.
        let waiting = {
            let locks = Arc::clone(&locks);
            tokio::spawn(async move { locks.lock("same").await })
        };
        assert!(
            tokio::time::timeout(Duration::from_millis(50), async {
                // Poll without consuming the task: it must not complete.
                loop {
                    if waiting.is_finished() {
                        break true;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .is_err(),
            "same-key duplicate should wait"
        );

        // A different key proceeds in parallel.
        let other = tokio::time::timeout(
            Duration::from_millis(200),
            locks.lock("other"),
        )
        .await
        .expect("different key must not block");
        drop(other);

        drop(first);
        let second = tokio::time::timeout(Duration::from_secs(1), waiting)
            .await
            .expect("waiter should proceed after release")
            .unwrap();
        drop(second);
    }

    #[test]
    fn preview_widths_use_dedicated_decode_lane() {
        let svc = ThumbService::new(2, 6);
        assert!(Arc::ptr_eq(
            svc.decode_semaphore_for(400),
            &svc.decode_semaphore
        ));
        assert!(Arc::ptr_eq(
            svc.decode_semaphore_for(1200),
            &svc.preview_semaphore
        ));
        assert!(!Arc::ptr_eq(
            svc.decode_semaphore_for(1200),
            svc.decode_semaphore_for(400)
        ));
    }
}
