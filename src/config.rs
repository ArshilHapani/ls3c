use std::net::SocketAddr;

use crate::error::AppError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CookieSecure {
    Auto,
    True,
    False,
}

#[derive(Debug, Clone)]
pub struct AuthConfig {
    pub enabled: bool,
    pub username: Option<String>,
    pub password: Option<String>,
    pub password_hash: Option<String>,
    pub session_secret: Vec<u8>,
    pub session_ttl_days: u64,
    pub cookie_secure: CookieSecure,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub bind_addr: SocketAddr,
    pub app_title: String,
    pub s3_endpoint: Option<String>,
    pub s3_region: String,
    pub s3_access_key: Option<String>,
    pub s3_access_secret: Option<String>,
    pub s3_force_path_style: bool,
    pub s3_buckets: Option<Vec<String>>,
    pub read_only: bool,
    pub thumb_concurrency: usize,
    /// Max concurrent source-image downloads for thumbnail generation.
    /// Downloads are bandwidth-bound, decode is CPU-bound, so they are
    /// bounded separately: holding a decode slot across a multi-MB S3
    /// download serialised whole grids behind `thumb_concurrency`.
    pub thumb_fetch_concurrency: usize,
    /// Embedded metadata cache. ON by default; set `CACHE_ENABLED=false`
    /// to opt out.
    pub cache_enabled: bool,
    pub cache_path: String,
    pub cache_ttl_secs: u64,
    /// Total cap (MiB) for cached thumbnail/image blobs; oldest evicted.
    pub cache_max_mb: u64,
    /// Cap (MiB) for redb's in-memory page cache.
    pub cache_mem_mb: usize,
    /// Seconds of inactivity before unloading the in-memory redb cache handle
    /// and purging freed heap pages (`0` disables idle unloading).
    pub cache_idle_unload_secs: u64,
    /// Per-object cap (MiB) for caching full image bytes; larger images
    /// stream uncached. Thumbnails are always cacheable.
    pub cache_image_max_mb: u64,
    pub auth: AuthConfig,
}

impl Config {
    pub fn from_env() -> Result<Self, AppError> {
        let dotenv = load_dotenv_file(".env");
        Self::from_lookup(|key| {
            std::env::var(key).ok().or_else(|| dotenv.get(key).cloned())
        })
    }

    pub fn from_lookup<F>(lookup: F) -> Result<Self, AppError>
    where
        F: Fn(&str) -> Option<String>,
    {
        let bind_raw = non_empty(&lookup, "BIND_ADDR")
            .unwrap_or_else(|| "0.0.0.0:8080".to_string());
        let bind_addr: SocketAddr = bind_raw.parse().map_err(|e| {
            AppError::Config(format!("invalid BIND_ADDR '{bind_raw}': {e}"))
        })?;

        let app_title = non_empty(&lookup, "APP_TITLE")
            .unwrap_or_else(|| "S3 Browser".to_string());

        let s3_endpoint = non_empty(&lookup, "S3_ENDPOINT");
        let s3_region = non_empty(&lookup, "S3_REGION")
            .unwrap_or_else(|| "us-east-1".to_string());

        let s3_access_key = non_empty(&lookup, "S3_ACCESS_KEY");
        let s3_access_secret = non_empty(&lookup, "S3_ACCESS_SECRET");
        if s3_access_key.is_some() != s3_access_secret.is_some() {
            return Err(AppError::Config(
                "S3_ACCESS_KEY and S3_ACCESS_SECRET must both be set or both \
                 unset"
                    .to_string(),
            ));
        }

        let s3_force_path_style =
            match non_empty(&lookup, "S3_FORCE_PATH_STYLE") {
                Some(v) => parse_bool("S3_FORCE_PATH_STYLE", &v)?,
                None => s3_endpoint.is_some(),
            };

        let s3_buckets = non_empty(&lookup, "S3_BUCKETS")
            .map(|raw| {
                raw.split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            .filter(|v| !v.is_empty());

        let read_only = match non_empty(&lookup, "READ_ONLY") {
            Some(v) => parse_bool("READ_ONLY", &v)?,
            None => true,
        };

        let thumb_concurrency =
            parse_positive_usize(&lookup, "THUMB_CONCURRENCY", 2)?;
        let thumb_fetch_concurrency =
            parse_positive_usize(&lookup, "THUMB_FETCH_CONCURRENCY", 3)?;

        // Embedded metadata cache: on by default, explicit opt-out.
        let cache_enabled = match non_empty(&lookup, "CACHE_ENABLED") {
            Some(v) => parse_bool("CACHE_ENABLED", &v)?,
            None => true,
        };

        let cache_path = non_empty(&lookup, "CACHE_PATH")
            .unwrap_or_else(|| "ls3c-cache.redb".to_string());

        let cache_ttl_secs = match non_empty(&lookup, "CACHE_TTL_SECS") {
            Some(v) => {
                let parsed: u64 = v.parse().map_err(|e| {
                    AppError::Config(format!(
                        "invalid CACHE_TTL_SECS '{v}': {e}"
                    ))
                })?;
                if parsed == 0 {
                    return Err(AppError::Config(
                        "CACHE_TTL_SECS must be at least 1 (use \
                         CACHE_ENABLED=false to disable the cache)"
                            .to_string(),
                    ));
                }
                parsed
            }
            None => 60,
        };

        let cache_max_mb = parse_cache_mb(&lookup, "CACHE_MAX_MB", 512)?;
        let cache_mem_mb = parse_positive_usize(&lookup, "CACHE_MEM_MB", 32)?;
        let cache_idle_unload_secs =
            match non_empty(&lookup, "CACHE_IDLE_UNLOAD_SECS") {
                Some(v) => v.parse::<u64>().map_err(|e| {
                    AppError::Config(format!(
                        "invalid CACHE_IDLE_UNLOAD_SECS '{v}': {e}"
                    ))
                })?,
                None => 120,
            };
        let cache_image_max_mb =
            parse_cache_mb(&lookup, "CACHE_IMAGE_MAX_MB", 25)?;

        let auth = parse_auth_config(&lookup)?;

        Ok(Self {
            bind_addr,
            app_title,
            s3_endpoint,
            s3_region,
            s3_access_key,
            s3_access_secret,
            s3_force_path_style,
            s3_buckets,
            read_only,
            thumb_concurrency,
            thumb_fetch_concurrency,
            cache_enabled,
            cache_path,
            cache_ttl_secs,
            cache_max_mb,
            cache_mem_mb,
            cache_idle_unload_secs,
            cache_image_max_mb,
            auth,
        })
    }
}

fn parse_positive_usize<F>(
    lookup: &F,
    key: &str,
    default: usize,
) -> Result<usize, AppError>
where
    F: Fn(&str) -> Option<String>,
{
    match non_empty(lookup, key) {
        Some(v) => {
            let parsed: usize = v.parse().map_err(|e| {
                AppError::Config(format!("invalid {key} '{v}': {e}"))
            })?;
            if parsed == 0 {
                return Err(AppError::Config(format!(
                    "{key} must be at least 1"
                )));
            }
            Ok(parsed)
        }
        None => Ok(default),
    }
}

fn parse_cache_mb<F>(
    lookup: &F,
    key: &str,
    default: u64,
) -> Result<u64, AppError>
where
    F: Fn(&str) -> Option<String>,
{
    match non_empty(lookup, key) {
        Some(v) => {
            let parsed: u64 = v.parse().map_err(|e| {
                AppError::Config(format!("invalid {key} '{v}': {e}"))
            })?;
            if parsed == 0 {
                return Err(AppError::Config(format!(
                    "{key} must be at least 1 (use CACHE_ENABLED=false to \
                     disable the cache)"
                )));
            }
            Ok(parsed)
        }
        None => Ok(default),
    }
}

fn parse_auth_config<F>(lookup: &F) -> Result<AuthConfig, AppError>
where
    F: Fn(&str) -> Option<String>,
{
    let username = non_empty(lookup, "AUTH_USERNAME");
    let password = non_empty(lookup, "AUTH_PASSWORD");
    let password_hash = non_empty(lookup, "AUTH_PASSWORD_HASH");

    let has_secret = password.is_some() || password_hash.is_some();
    if username.is_some() != has_secret {
        return Err(AppError::Config(
            "AUTH_USERNAME must be paired with AUTH_PASSWORD or \
             AUTH_PASSWORD_HASH"
                .to_string(),
        ));
    }

    let enabled = username.is_some() && has_secret;

    let session_secret = match non_empty(lookup, "AUTH_SESSION_SECRET") {
        Some(secret) => {
            if enabled && secret.len() < 32 {
                tracing::warn!(
                    "AUTH_SESSION_SECRET is shorter than 32 bytes; consider \
                     using a stronger secret"
                );
            }
            secret.into_bytes()
        }
        None => {
            let mut bytes = vec![0u8; 32];
            rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut bytes);
            if enabled {
                tracing::warn!(
                    "AUTH_SESSION_SECRET is unset; generated an ephemeral \
                     secret (sessions will reset on container restart)"
                );
            }
            bytes
        }
    };

    let session_ttl_days = match non_empty(lookup, "AUTH_SESSION_TTL_DAYS") {
        Some(v) => {
            let days: u64 = v.parse().map_err(|e| {
                AppError::Config(format!(
                    "invalid AUTH_SESSION_TTL_DAYS '{v}': {e}"
                ))
            })?;
            if days == 0 {
                return Err(AppError::Config(
                    "AUTH_SESSION_TTL_DAYS must be at least 1".to_string(),
                ));
            }
            days
        }
        None => 30,
    };

    let cookie_secure = match non_empty(lookup, "AUTH_COOKIE_SECURE") {
        Some(v) => match v.to_ascii_lowercase().as_str() {
            "auto" => CookieSecure::Auto,
            "true" | "1" | "yes" => CookieSecure::True,
            "false" | "0" | "no" => CookieSecure::False,
            _ => {
                return Err(AppError::Config(format!(
                    "invalid AUTH_COOKIE_SECURE '{v}': expected auto, true, \
                     or false"
                )));
            }
        },
        None => CookieSecure::Auto,
    };

    Ok(AuthConfig {
        enabled,
        username,
        password,
        password_hash,
        session_secret,
        session_ttl_days,
        cookie_secure,
    })
}

fn load_dotenv_file(path: &str) -> std::collections::HashMap<String, String> {
    let mut map = std::collections::HashMap::new();
    let Ok(contents) = std::fs::read_to_string(path) else {
        return map;
    };
    for raw_line in contents.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line).trim();
        let Some((key, val)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if key.is_empty() {
            continue;
        }
        let val = val.trim();
        let unquoted = if (val.starts_with('\'') && val.ends_with('\''))
            || (val.starts_with('"') && val.ends_with('"'))
        {
            &val[1..val.len().saturating_sub(1)]
        } else {
            val
        };
        map.insert(key.to_string(), unquoted.to_string());
    }
    map
}

fn non_empty<F>(lookup: &F, key: &str) -> Option<String>
where
    F: Fn(&str) -> Option<String>,
{
    lookup(key)
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn parse_bool(key: &str, raw: &str) -> Result<bool, AppError> {
    match raw.to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" => Ok(true),
        "false" | "0" | "no" => Ok(false),
        _ => Err(AppError::Config(format!(
            "invalid {key} '{raw}': expected true or false"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn map_lookup<'a>(
        pairs: &'a [(&'a str, &'a str)],
    ) -> impl Fn(&str) -> Option<String> + 'a {
        let map: HashMap<&str, &str> = pairs.iter().copied().collect();
        move |k| map.get(k).map(|v| (*v).to_string())
    }

    #[test]
    fn defaults_are_sensible() {
        let cfg = Config::from_lookup(map_lookup(&[])).unwrap();
        assert_eq!(cfg.bind_addr.to_string(), "0.0.0.0:8080");
        assert_eq!(cfg.app_title, "S3 Browser");
        assert_eq!(cfg.s3_region, "us-east-1");
        assert!(!cfg.s3_force_path_style);
        assert!(cfg.read_only);
        assert_eq!(cfg.thumb_concurrency, 2);
        assert_eq!(cfg.thumb_fetch_concurrency, 3);
        // Embedded metadata cache is on by default.
        assert!(cfg.cache_enabled);
        assert_eq!(cfg.cache_path, "ls3c-cache.redb");
        assert_eq!(cfg.cache_ttl_secs, 60);
        assert_eq!(cfg.cache_max_mb, 512);
        assert_eq!(cfg.cache_mem_mb, 32);
        assert_eq!(cfg.cache_idle_unload_secs, 120);
        assert_eq!(cfg.cache_image_max_mb, 25);
        assert!(!cfg.auth.enabled);
        assert_eq!(cfg.auth.session_ttl_days, 30);
        assert_eq!(cfg.auth.cookie_secure, CookieSecure::Auto);
    }

    #[test]
    fn thumb_concurrency_zero_is_rejected() {
        for key in ["THUMB_CONCURRENCY", "THUMB_FETCH_CONCURRENCY"] {
            let err =
                Config::from_lookup(map_lookup(&[(key, "0")])).unwrap_err();
            assert!(matches!(err, AppError::Config(_)), "{key}");
        }
        let cfg = Config::from_lookup(map_lookup(&[
            ("THUMB_CONCURRENCY", "4"),
            ("THUMB_FETCH_CONCURRENCY", "8"),
        ]))
        .unwrap();
        assert_eq!(cfg.thumb_concurrency, 4);
        assert_eq!(cfg.thumb_fetch_concurrency, 8);
    }

    #[test]
    fn cache_can_be_disabled_and_tuned() {
        let cfg = Config::from_lookup(map_lookup(&[
            ("CACHE_ENABLED", "false"),
            ("CACHE_PATH", "/data/cache.redb"),
            ("CACHE_TTL_SECS", "15"),
            ("CACHE_MAX_MB", "128"),
            ("CACHE_MEM_MB", "64"),
            ("CACHE_IDLE_UNLOAD_SECS", "0"),
            ("CACHE_IMAGE_MAX_MB", "10"),
        ]))
        .unwrap();
        assert!(!cfg.cache_enabled);
        assert_eq!(cfg.cache_path, "/data/cache.redb");
        assert_eq!(cfg.cache_ttl_secs, 15);
        assert_eq!(cfg.cache_max_mb, 128);
        assert_eq!(cfg.cache_mem_mb, 64);
        assert_eq!(cfg.cache_idle_unload_secs, 0);
        assert_eq!(cfg.cache_image_max_mb, 10);
    }

    #[test]
    fn cache_mem_mb_zero_is_rejected() {
        let err = Config::from_lookup(map_lookup(&[("CACHE_MEM_MB", "0")]))
            .unwrap_err();
        assert!(matches!(err, AppError::Config(_)));
    }

    #[test]
    fn cache_caps_zero_are_rejected() {
        for key in ["CACHE_MAX_MB", "CACHE_IMAGE_MAX_MB"] {
            let err =
                Config::from_lookup(map_lookup(&[(key, "0")])).unwrap_err();
            assert!(matches!(err, AppError::Config(_)), "{key}");
        }
    }

    #[test]
    fn cache_ttl_zero_is_rejected() {
        let err = Config::from_lookup(map_lookup(&[("CACHE_TTL_SECS", "0")]))
            .unwrap_err();
        assert!(matches!(err, AppError::Config(_)));
    }

    #[test]
    fn path_style_defaults_true_with_custom_endpoint() {
        let cfg = Config::from_lookup(map_lookup(&[(
            "S3_ENDPOINT",
            "https://minio.local:9000",
        )]))
        .unwrap();
        assert!(cfg.s3_force_path_style);
    }

    #[test]
    fn partial_s3_credentials_fail() {
        let err = Config::from_lookup(map_lookup(&[("S3_ACCESS_KEY", "abc")]))
            .unwrap_err();
        assert!(matches!(err, AppError::Config(_)));
    }

    #[test]
    fn partial_auth_credentials_fail() {
        let err =
            Config::from_lookup(map_lookup(&[("AUTH_USERNAME", "admin")]))
                .unwrap_err();
        assert!(matches!(err, AppError::Config(_)));
    }

    #[test]
    fn auth_enables_with_user_and_password() {
        let cfg = Config::from_lookup(map_lookup(&[
            ("AUTH_USERNAME", "admin"),
            ("AUTH_PASSWORD", "secret"),
            ("AUTH_COOKIE_SECURE", "true"),
        ]))
        .unwrap();
        assert!(cfg.auth.enabled);
        assert_eq!(cfg.auth.cookie_secure, CookieSecure::True);
    }

    #[test]
    fn s3_buckets_parses_comma_separated_list() {
        let cfg = Config::from_lookup(map_lookup(&[(
            "S3_BUCKETS",
            " media , backups , ",
        )]))
        .unwrap();
        assert_eq!(
            cfg.s3_buckets,
            Some(vec!["media".to_string(), "backups".to_string()])
        );
    }
}
