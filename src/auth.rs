use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use argon2::{Argon2, PasswordHash, PasswordVerifier};
use axum::{
    extract::{ConnectInfo, Request, State},
    http::{
        HeaderMap, HeaderValue,
        header::{COOKIE, SET_COOKIE},
    },
    middleware::Next,
    response::Response,
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use subtle::ConstantTimeEq;

use crate::{
    config::{AuthConfig, CookieSecure},
    error::AppError,
    handlers::AppState,
};

type HmacSha256 = Hmac<Sha256>;

pub const SESSION_COOKIE_NAME: &str = "ls3c_session";
const RATE_LIMIT_WINDOW: Duration = Duration::from_secs(60);
const RATE_LIMIT_MAX_ATTEMPTS: usize = 10;

#[derive(Debug, Serialize, Deserialize)]
pub struct Claims {
    pub sub: String,
    pub iat: u64,
    pub exp: u64,
}

#[derive(Clone)]
pub struct RateLimiter {
    attempts: Arc<Mutex<HashMap<IpAddr, Vec<Instant>>>>,
}

impl RateLimiter {
    pub fn new() -> Self {
        Self {
            attempts: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn check_and_record(&self, ip: IpAddr) -> Result<(), AppError> {
        self.check_and_record_at(ip, Instant::now())
    }

    fn check_and_record_at(
        &self,
        ip: IpAddr,
        now: Instant,
    ) -> Result<(), AppError> {
        let mut map = self
            .attempts
            .lock()
            .map_err(|_| AppError::Internal("rate limiter poisoned".into()))?;

        if map.len() > 1024 {
            map.retain(|_, times| {
                times.retain(|&t| {
                    now.saturating_duration_since(t) < RATE_LIMIT_WINDOW
                });
                !times.is_empty()
            });
        }

        let entry = map.entry(ip).or_default();
        entry.retain(|&t| now.saturating_duration_since(t) < RATE_LIMIT_WINDOW);

        if entry.len() >= RATE_LIMIT_MAX_ATTEMPTS {
            return Err(AppError::TooManyRequests);
        }

        entry.push(now);
        Ok(())
    }
}

pub fn extract_client_ip(
    headers: &HeaderMap,
    connect_info: Option<&ConnectInfo<SocketAddr>>,
) -> IpAddr {
    if let Some(xff) =
        headers.get("x-forwarded-for").and_then(|v| v.to_str().ok())
    {
        for part in xff.split(',') {
            if let Ok(ip) = part.trim().parse::<IpAddr>() {
                return ip;
            }
        }
    }

    if let Some(xri) = headers.get("x-real-ip").and_then(|v| v.to_str().ok())
        && let Ok(ip) = xri.trim().parse::<IpAddr>()
    {
        return ip;
    }

    connect_info
        .map(|ci| ci.0.ip())
        .unwrap_or_else(|| IpAddr::from([127, 0, 0, 1]))
}

pub fn verify_credentials(
    cfg: &AuthConfig,
    username: &str,
    password: &str,
) -> Result<bool, AppError> {
    let Some(expected_user) = cfg.username.as_deref() else {
        return Ok(false);
    };

    let user_match = constant_time_eq_str(username, expected_user);

    let pass_match = if let Some(hash) = cfg.password_hash.as_deref() {
        let parsed = PasswordHash::new(hash).map_err(|e| {
            AppError::Internal(format!("invalid AUTH_PASSWORD_HASH: {e}"))
        })?;
        Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok()
    } else if let Some(expected_pass) = cfg.password.as_deref() {
        constant_time_eq_str(password, expected_pass)
    } else {
        false
    };

    Ok(user_match && pass_match)
}

fn constant_time_eq_str(a: &str, b: &str) -> bool {
    a.as_bytes().ct_eq(b.as_bytes()).into()
}

pub fn sign_token(
    secret: &[u8],
    sub: &str,
    ttl_seconds: u64,
    now: u64,
) -> Result<String, AppError> {
    let claims = Claims {
        sub: sub.to_string(),
        iat: now,
        exp: now.saturating_add(ttl_seconds),
    };
    let payload_json = serde_json::to_vec(&claims)
        .map_err(|e| AppError::Internal(format!("token serialize: {e}")))?;
    let payload_b64 = URL_SAFE_NO_PAD.encode(payload_json);

    let mut mac = HmacSha256::new_from_slice(secret)
        .map_err(|e| AppError::Internal(format!("hmac init: {e}")))?;
    mac.update(payload_b64.as_bytes());
    let sig = mac.finalize().into_bytes();
    let sig_b64 = URL_SAFE_NO_PAD.encode(sig);

    Ok(format!("{payload_b64}.{sig_b64}"))
}

pub fn verify_token(secret: &[u8], token: &str, now: u64) -> Option<Claims> {
    let (payload_b64, sig_b64) = token.split_once('.')?;
    if payload_b64.is_empty() || sig_b64.is_empty() {
        return None;
    }

    let sig_bytes = URL_SAFE_NO_PAD.decode(sig_b64).ok()?;
    let mut mac = HmacSha256::new_from_slice(secret).ok()?;
    mac.update(payload_b64.as_bytes());
    mac.verify_slice(&sig_bytes).ok()?;

    let payload_bytes = URL_SAFE_NO_PAD.decode(payload_b64).ok()?;
    let claims: Claims = serde_json::from_slice(&payload_bytes).ok()?;

    if claims.exp <= now || claims.iat > now.saturating_add(60) {
        return None;
    }

    Some(claims)
}

pub fn should_refresh(claims: &Claims, ttl_seconds: u64, now: u64) -> bool {
    now.saturating_sub(claims.iat) > ttl_seconds / 2
}

pub fn extract_session_cookie(headers: &HeaderMap) -> Option<&str> {
    for header_val in headers.get_all(COOKIE) {
        let Ok(raw) = header_val.to_str() else {
            continue;
        };
        for part in raw.split(';') {
            let trimmed = part.trim();
            if let Some(val) = trimmed.strip_prefix("ls3c_session=")
                && !val.is_empty()
            {
                return Some(val);
            }
        }
    }
    None
}

pub fn is_request_secure(
    cfg: &AuthConfig,
    headers: &HeaderMap,
    is_https_uri: bool,
) -> bool {
    match cfg.cookie_secure {
        CookieSecure::True => true,
        CookieSecure::False => false,
        CookieSecure::Auto => {
            if is_https_uri {
                return true;
            }
            headers
                .get("x-forwarded-proto")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.split(',').next())
                .map(|v| v.trim().eq_ignore_ascii_case("https"))
                .unwrap_or(false)
        }
    }
}

pub fn build_session_cookie(
    token: &str,
    ttl_seconds: u64,
    secure: bool,
) -> String {
    let secure_attr = if secure { "; Secure" } else { "" };
    format!(
        "{SESSION_COOKIE_NAME}={token}; HttpOnly; SameSite=Lax; Path=/; \
         Max-Age={ttl_seconds}{secure_attr}"
    )
}

pub fn build_clear_cookie(secure: bool) -> String {
    let secure_attr = if secure { "; Secure" } else { "" };
    format!(
        "{SESSION_COOKIE_NAME}=; HttpOnly; SameSite=Lax; Path=/; \
         Max-Age=0{secure_attr}"
    )
}

pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub fn is_authenticated(
    cfg: &AuthConfig,
    headers: &HeaderMap,
    now: u64,
) -> Option<Claims> {
    let token = extract_session_cookie(headers)?;
    verify_token(&cfg.session_secret, token, now)
}

pub async fn require_auth(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Result<Response, AppError> {
    let auth = &state.config.auth;
    if !auth.enabled {
        return Ok(next.run(req).await);
    }

    let now = unix_now();
    let Some(claims) = is_authenticated(auth, req.headers(), now) else {
        return Err(AppError::Unauthorized);
    };

    let ttl_seconds = auth.session_ttl_days.saturating_mul(86_400);
    let refresh_cookie = if should_refresh(&claims, ttl_seconds, now) {
        let is_https = req.uri().scheme_str() == Some("https");
        let secure = is_request_secure(auth, req.headers(), is_https);
        let new_token =
            sign_token(&auth.session_secret, &claims.sub, ttl_seconds, now)?;
        Some(build_session_cookie(&new_token, ttl_seconds, secure))
    } else {
        None
    };

    let mut res = next.run(req).await;
    if let Some(cookie) = refresh_cookie
        && let Ok(val) = HeaderValue::from_str(&cookie)
    {
        res.headers_mut().append(SET_COOKIE, val);
    }

    Ok(res)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sign_and_verify_round_trip() {
        let secret = b"0123456789abcdef0123456789abcdef";
        let now = 1_700_000_000;
        let token = sign_token(secret, "admin", 3600, now).unwrap();

        let claims = verify_token(secret, &token, now + 100).unwrap();
        assert_eq!(claims.sub, "admin");
        assert_eq!(claims.iat, now);
        assert_eq!(claims.exp, now + 3600);
    }

    #[test]
    fn tampered_or_expired_token_rejected() {
        let secret = b"0123456789abcdef0123456789abcdef";
        let now = 1_700_000_000;
        let token = sign_token(secret, "admin", 60, now).unwrap();

        // Expired
        assert!(verify_token(secret, &token, now + 60).is_none());

        // Tampered signature
        let mut tampered = token.clone();
        let last = tampered.pop().unwrap();
        tampered.push(if last == 'a' { 'b' } else { 'a' });
        assert!(verify_token(secret, &tampered, now + 10).is_none());
    }

    #[test]
    fn sliding_refresh_triggers_after_half_ttl() {
        let claims = Claims {
            sub: "admin".into(),
            iat: 1000,
            exp: 2000,
        };
        assert!(!should_refresh(&claims, 1000, 1400));
        assert!(should_refresh(&claims, 1000, 1600));
    }

    #[test]
    fn argon2_and_plaintext_verification() {
        use argon2::{PasswordHasher, password_hash::SaltString};

        let salt = SaltString::generate(&mut rand::thread_rng());
        let hash = Argon2::default()
            .hash_password(b"hunter2", &salt)
            .unwrap()
            .to_string();

        let cfg = AuthConfig {
            enabled: true,
            username: Some("alice".into()),
            password: Some("wrong-fallback".into()),
            password_hash: Some(hash),
            session_secret: vec![1; 32],
            session_ttl_days: 30,
            cookie_secure: CookieSecure::Auto,
        };

        assert!(verify_credentials(&cfg, "alice", "hunter2").unwrap());
        assert!(!verify_credentials(&cfg, "alice", "wrong-fallback").unwrap());
        assert!(!verify_credentials(&cfg, "bob", "hunter2").unwrap());
    }

    #[test]
    fn rate_limiter_blocks_after_limit() {
        let rl = RateLimiter::new();
        let ip = IpAddr::from([10, 0, 0, 1]);
        let now = Instant::now();

        for _ in 0..RATE_LIMIT_MAX_ATTEMPTS {
            rl.check_and_record_at(ip, now).unwrap();
        }
        let err = rl.check_and_record_at(ip, now).unwrap_err();
        assert!(matches!(err, AppError::TooManyRequests));

        // After window expires, requests are allowed again.
        rl.check_and_record_at(ip, now + Duration::from_secs(61))
            .unwrap();
    }
}
