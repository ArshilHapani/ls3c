use std::{io::Cursor, sync::Arc};

use bytes::Bytes;
use image::{ImageFormat, imageops::FilterType};
use tokio::sync::Semaphore;

use crate::{
    error::AppError,
    s3::{GetObjectOutcome, S3Service},
};

const MAX_SOURCE_BYTES: usize = 50 * 1024 * 1024;
const MIN_WIDTH: u32 = 64;
const MAX_WIDTH: u32 = 1200;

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
        content_type: &'static str,
        etag: Option<String>,
    },
}

impl ThumbService {
    pub fn new(concurrency: usize) -> Self {
        Self {
            semaphore: Arc::new(Semaphore::new(concurrency.max(1))),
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
            resize_to_webp_or_jpeg(&collected, clamped_w)
        })
        .await
        .map_err(|e| {
            AppError::Internal(format!("thumbnail task failed: {e}"))
        })??;

        let thumb_etag = etag.map(|e| format_thumb_etag(&e, clamped_w));

        Ok(ThumbOutcome::Ok {
            bytes: encoded.0,
            content_type: encoded.1,
            etag: thumb_etag,
        })
    }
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

    let mut out = Cursor::new(Vec::new());
    if resized.write_to(&mut out, ImageFormat::WebP).is_ok() {
        return Ok((Bytes::from(out.into_inner()), "image/webp"));
    }

    let mut jpeg_out = Cursor::new(Vec::new());
    resized
        .to_rgb8()
        .write_to(&mut jpeg_out, ImageFormat::Jpeg)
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
    use image::{ImageBuffer, Rgba};

    use super::*;

    #[test]
    fn resizes_wide_image_preserving_aspect_ratio() {
        let img: ImageBuffer<Rgba<u8>, Vec<u8>> =
            ImageBuffer::from_pixel(800, 400, Rgba([20, 120, 220, 255]));
        let mut png_bytes = Cursor::new(Vec::new());
        img.write_to(&mut png_bytes, ImageFormat::Png).unwrap();

        let (bytes, mime) =
            resize_to_webp_or_jpeg(&png_bytes.into_inner(), 400).unwrap();
        assert_eq!(mime, "image/webp");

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
}
