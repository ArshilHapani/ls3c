use std::{
    collections::{HashMap, VecDeque},
    io::Cursor,
    sync::{Arc, Mutex},
};

use bytes::Bytes;
use image::{
    ImageReader, Limits, codecs::jpeg::JpegEncoder, imageops::FilterType,
};
use tokio::sync::Semaphore;

use crate::{
    error::AppError,
    s3::{GetObjectOutcome, S3Service},
};

const MAX_SOURCE_BYTES: usize = 50 * 1024 * 1024;
const MAX_DECODE_ALLOC_BYTES: u64 = 256 * 1024 * 1024;
const MIN_WIDTH: u32 = 64;
const MAX_WIDTH: u32 = 1200;
const CACHE_MAX_ENTRIES: usize = 200;

#[derive(Default)]
struct ThumbCache {
    map: HashMap<String, (Bytes, Option<String>)>,
    order: VecDeque<String>,
}

impl ThumbCache {
    fn get(&self, key: &str) -> Option<(Bytes, Option<String>)> {
        self.map.get(key).cloned()
    }

    fn insert(&mut self, key: String, val: (Bytes, Option<String>)) {
        if let std::collections::hash_map::Entry::Occupied(mut e) =
            self.map.entry(key.clone())
        {
            e.insert(val);
            return;
        }
        while self.order.len() >= CACHE_MAX_ENTRIES {
            if let Some(oldest) = self.order.pop_front() {
                self.map.remove(&oldest);
            }
        }
        self.order.push_back(key.clone());
        self.map.insert(key, val);
    }
}

#[derive(Clone)]
pub struct ThumbService {
    semaphore: Arc<Semaphore>,
    cache: Arc<Mutex<ThumbCache>>,
}

pub enum ThumbOutcome {
    NotModified {
        etag: Option<String>,
    },
    Ok {
        bytes: Bytes,
        content_type: &'static str,
        etag: Option<String>,
    },
}

impl ThumbService {
    pub fn new(concurrency: usize) -> Self {
        Self {
            semaphore: Arc::new(Semaphore::new(concurrency.max(1))),
            cache: Arc::new(Mutex::new(ThumbCache::default())),
        }
    }

    pub fn invalidate(&self, bucket: &str, key: &str) {
        let prefix = format!("{bucket}/{key}@");
        if let Ok(mut guard) = self.cache.lock() {
            guard.map.retain(|k, _| !k.starts_with(&prefix));
            guard.order.retain(|k| !k.starts_with(&prefix));
        }
    }

    pub async fn generate(
        &self,
        s3: &S3Service,
        bucket: &str,
        key: &str,
        width: u32,
        if_none_match: Option<&str>,
    ) -> Result<ThumbOutcome, AppError> {
        let clamped_w = width.clamp(MIN_WIDTH, MAX_WIDTH);
        let cache_key = format!("{bucket}/{key}@{clamped_w}");
        if let Ok(guard) = self.cache.lock()
            && let Some((cached_bytes, cached_etag)) = guard.get(&cache_key)
        {
            if let (Some(req_etag), Some(tag)) = (if_none_match, &cached_etag)
                && req_etag.trim() == tag.as_str()
            {
                return Ok(ThumbOutcome::NotModified { etag: cached_etag });
            }
            return Ok(ThumbOutcome::Ok {
                bytes: cached_bytes,
                content_type: "image/jpeg",
                etag: cached_etag,
            });
        }

        let raw_if_none_match =
            if_none_match.map(|val| strip_thumb_etag_suffix(val, clamped_w));

        let _permit = self.semaphore.acquire().await.map_err(|_| {
            AppError::Internal("thumbnail semaphore closed".into())
        })?;

        let outcome = s3
            .get_object(bucket, key, None, raw_if_none_match.as_deref())
            .await?;

        let (etag, content_length, body) = match outcome {
            GetObjectOutcome::NotModified { etag } => {
                return Ok(ThumbOutcome::NotModified {
                    etag: etag.map(|e| format_thumb_etag(&e, clamped_w)),
                });
            }
            GetObjectOutcome::Ok {
                etag,
                content_length,
                body,
                ..
            } => (etag, content_length, body),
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

        let encoded = tokio::task::spawn_blocking(move || {
            decode_and_resize(collected, clamped_w)
        })
        .await
        .map_err(|e| {
            AppError::Internal(format!("thumbnail task failed: {e}"))
        })??;

        let thumb_etag = etag.map(|e| format_thumb_etag(&e, clamped_w));

        if let Ok(mut guard) = self.cache.lock() {
            guard.insert(cache_key, (encoded.0.clone(), thumb_etag.clone()));
        }

        Ok(ThumbOutcome::Ok {
            bytes: encoded.0,
            content_type: encoded.1,
            etag: thumb_etag,
        })
    }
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
    encode_resized_jpeg(img, max_width)
}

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
    fn cache_invalidate_evicts_all_widths_for_key() {
        let svc = ThumbService::new(1);
        {
            let mut guard = svc.cache.lock().unwrap();
            guard.insert("b/img.jpg@400".into(), (Bytes::from("a"), None));
            guard.insert("b/img.jpg@128".into(), (Bytes::from("b"), None));
            guard.insert("b/other.jpg@400".into(), (Bytes::from("c"), None));
        }
        svc.invalidate("b", "img.jpg");
        let guard = svc.cache.lock().unwrap();
        assert!(guard.get("b/img.jpg@400").is_none());
        assert!(guard.get("b/img.jpg@128").is_none());
        assert!(guard.get("b/other.jpg@400").is_some());
    }
}
