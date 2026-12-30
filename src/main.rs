mod auth;
mod cache;
mod config;
mod error;
mod handlers;
mod memory;
mod s3;
mod thumb;

use mimalloc::MiMalloc;

#[global_allocator]
static GLOBAL: MiMalloc = MiMalloc;

use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpStream},
    sync::Arc,
    time::Duration,
};

use axum::{
    Router,
    extract::DefaultBodyLimit,
    middleware,
    routing::{delete, get, post},
};
use tracing_subscriber::EnvFilter;

use crate::{
    auth::{RateLimiter, require_auth},
    cache::{build_cache, scope_fingerprint},
    config::Config,
    handlers::AppState,
    s3::S3Service,
    thumb::ThumbService,
};

#[tokio::main]
async fn main() {
    if std::env::args().any(|a| a == "--healthcheck") {
        std::process::exit(run_healthcheck());
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let cfg = match Config::from_env() {
        Ok(c) => Arc::new(c),
        Err(e) => {
            tracing::error!(error = %e, "failed to load configuration");
            std::process::exit(1);
        }
    };

    if !cfg.auth.enabled {
        tracing::warn!(
            "authentication is DISABLED (AUTH_USERNAME / AUTH_PASSWORD not \
             set); all endpoints are publicly accessible"
        );
    }

    let s3 = S3Service::from_config(&cfg).await;
    let cache = build_cache(&cfg);
    if cfg.cache_enabled && cfg.cache_idle_unload_secs > 0 {
        tokio::spawn(memory::run_idle_reclaimer(
            Arc::clone(&cache),
            cfg.cache_idle_unload_secs,
        ));
    }
    let state = AppState {
        config: Arc::clone(&cfg),
        s3: Some(s3),
        thumb: ThumbService::new(
            cfg.thumb_concurrency,
            cfg.thumb_fetch_concurrency,
        ),
        rate_limiter: RateLimiter::new(),
        cache_scope: scope_fingerprint(&cfg),
        cache,
    };

    let app = build_router(state);
    let addr = cfg.bind_addr;

    tracing::info!(
        %addr,
        title = %cfg.app_title,
        endpoint = cfg.s3_endpoint.as_deref().unwrap_or("aws-default"),
        region = %cfg.s3_region,
        force_path_style = cfg.s3_force_path_style,
        static_creds = cfg.s3_access_key.is_some(),
        auth_enabled = cfg.auth.enabled,
        cache_enabled = cfg.cache_enabled,
        cache_mem_mb = cfg.cache_mem_mb,
        cache_idle_unload_secs = cfg.cache_idle_unload_secs,
        "starting ls3c server"
    );

    let listener = match tokio::net::TcpListener::bind(addr).await {
        Ok(l) => l,
        Err(e) => {
            tracing::error!(%addr, error = %e, "failed to bind listener");
            std::process::exit(1);
        }
    };

    if let Err(e) = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await
    {
        tracing::error!(error = %e, "server error");
        std::process::exit(1);
    }
}

pub fn build_router(state: AppState) -> Router {
    let protected = Router::new()
        .route("/api/buckets", get(handlers::list_buckets))
        .route("/api/buckets/{bucket}", get(handlers::list_objects))
        .route("/api/summary/{bucket}", get(handlers::get_bucket_summary))
        .route(
            "/api/object/{bucket}",
            get(handlers::get_object)
                .post(handlers::put_object)
                .delete(handlers::delete_object)
                .layer(DefaultBodyLimit::max(100 * 1024 * 1024)),
        )
        .route("/api/folder/{bucket}", delete(handlers::delete_folder))
        .route("/api/meta/{bucket}", get(handlers::get_meta))
        .route("/api/thumb/{bucket}", get(handlers::get_thumb))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            require_auth,
        ));

    Router::new()
        .route("/", get(handlers::index))
        .route("/manifest.json", get(handlers::manifest))
        .route("/logo.png", get(handlers::logo))
        .route("/health", get(handlers::health))
        .route("/api/auth/status", get(handlers::auth_status))
        .route("/api/login", post(handlers::login))
        .route("/api/logout", post(handlers::logout))
        .merge(protected)
        .with_state(state)
}

fn run_healthcheck() -> i32 {
    let bind_addr = std::env::var("BIND_ADDR")
        .unwrap_or_else(|_| "127.0.0.1:8080".to_string());
    let port = bind_addr
        .rsplit_once(':')
        .and_then(|(_, p)| p.parse::<u16>().ok())
        .unwrap_or(8080);
    let target = SocketAddr::from(([127, 0, 0, 1], port));

    let Ok(mut stream) =
        TcpStream::connect_timeout(&target, Duration::from_secs(2))
    else {
        return 1;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let req = b"GET /health HTTP/1.0\r\nHost: localhost\r\n\r\n";
    if stream.write_all(req).is_err() {
        return 1;
    }
    let mut buf = [0u8; 64];
    let Ok(n) = stream.read(&mut buf) else {
        return 1;
    };
    let head = String::from_utf8_lossy(&buf[..n]);
    if head.contains("200 OK") { 0 } else { 1 }
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) = tokio::signal::unix::signal(
            tokio::signal::unix::SignalKind::terminate(),
        ) {
            sig.recv().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    tracing::info!("shutdown signal received");
}

#[cfg(test)]
mod tests {
    use axum::{
        body::Body,
        http::{Request, StatusCode, header::CONTENT_TYPE},
    };
    use tower::ServiceExt;

    use super::*;
    use crate::{
        cache::DisabledCache,
        config::{AuthConfig, CookieSecure},
    };

    fn test_state(auth_enabled: bool) -> AppState {
        let cfg = Config {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            app_title: "Test S3".into(),
            s3_endpoint: None,
            s3_region: "us-east-1".into(),
            s3_access_key: None,
            s3_access_secret: None,
            s3_force_path_style: false,
            s3_buckets: None,
            read_only: true,
            thumb_concurrency: 2,
            thumb_fetch_concurrency: 6,
            cache_enabled: false,
            cache_path: "ls3c-cache.redb".into(),
            cache_ttl_secs: 60,
            cache_max_mb: 512,
            cache_mem_mb: 32,
            cache_idle_unload_secs: 120,
            cache_image_max_mb: 25,
            auth: AuthConfig {
                enabled: auth_enabled,
                username: auth_enabled.then(|| "admin".into()),
                password: auth_enabled.then(|| "secret".into()),
                password_hash: None,
                session_secret: vec![7; 32],
                session_ttl_days: 30,
                cookie_secure: CookieSecure::Auto,
            },
        };
        AppState {
            config: Arc::new(cfg),
            s3: None,
            thumb: ThumbService::new(2, 6),
            rate_limiter: RateLimiter::new(),
            cache: Arc::new(DisabledCache),
            cache_scope: "test-scope".into(),
        }
    }

    #[tokio::test]
    async fn health_and_auth_status_work() {
        let app = build_router(test_state(true));

        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);

        let res = app
            .oneshot(
                Request::builder()
                    .uri("/api/auth/status")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn protected_routes_require_auth_when_enabled() {
        let app = build_router(test_state(true));

        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/buckets")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);

        // Login and reuse cookie
        let login_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/login")
                    .header(CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        r#"{"username":"admin","password":"secret"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(login_res.status(), StatusCode::OK);
        let cookie_hdr = login_res
            .headers()
            .get("set-cookie")
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();

        // With valid cookie, auth middleware passes (reaches handler, which
        // returns 500 here only because s3 is None in this unit test).
        let authed_res = app
            .oneshot(
                Request::builder()
                    .uri("/api/buckets")
                    .header("cookie", cookie_hdr)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_ne!(authed_res.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn write_endpoints_blocked_when_read_only() {
        let app = build_router(test_state(false));

        let post_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/object/mybucket?key=test.txt")
                    .body(Body::from("hello"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(post_res.status(), StatusCode::FORBIDDEN);

        let del_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri("/api/object/mybucket?key=test.txt")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(del_res.status(), StatusCode::FORBIDDEN);

        let del_folder_res = app
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri("/api/folder/mybucket?prefix=test/")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(del_folder_res.status(), StatusCode::FORBIDDEN);
    }
}
