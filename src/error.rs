use axum::{
    Json,
    http::{StatusCode, header::CACHE_CONTROL},
    response::{IntoResponse, Response},
};
use serde::Serialize;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum AppError {
    #[error("configuration error: {0}")]
    Config(String),

    #[error("unauthorized")]
    Unauthorized,

    #[error("forbidden: {0}")]
    Forbidden(String),

    #[error("too many login attempts, please try again later")]
    TooManyRequests,

    #[error("bad request: {0}")]
    BadRequest(String),

    #[error("not found: {0}")]
    NotFound(String),

    #[error("range not satisfiable")]
    RangeNotSatisfiable,

    #[error("upstream storage error: {0}")]
    S3(String),

    #[error("internal error: {0}")]
    Internal(String),
}

#[derive(Serialize)]
struct ErrorBody<'a> {
    error: &'a str,
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let status = match &self {
            Self::Config(_) | Self::Internal(_) => {
                StatusCode::INTERNAL_SERVER_ERROR
            }
            Self::Unauthorized => StatusCode::UNAUTHORIZED,
            Self::Forbidden(_) => StatusCode::FORBIDDEN,
            Self::TooManyRequests => StatusCode::TOO_MANY_REQUESTS,
            Self::BadRequest(_) => StatusCode::BAD_REQUEST,
            Self::NotFound(_) => StatusCode::NOT_FOUND,
            Self::RangeNotSatisfiable => StatusCode::RANGE_NOT_SATISFIABLE,
            Self::S3(_) => StatusCode::BAD_GATEWAY,
        };

        let msg = self.to_string();
        if status.is_server_error() {
            tracing::error!(%status, error = %msg, "request failed");
        }

        // Failures must never be cached by the browser or a proxy: a
        // transient thumbnail/preview error would otherwise stick as a
        // permanently broken image. Clients retry with backoff instead.
        (
            status,
            [(CACHE_CONTROL, "no-store")],
            Json(ErrorBody { error: &msg }),
        )
            .into_response()
    }
}

#[cfg(test)]
mod tests {
    use axum::http::header::CACHE_CONTROL;

    use super::*;

    #[test]
    fn error_responses_are_never_cached() {
        for err in [
            AppError::S3("upstream down".into()),
            AppError::BadRequest("bad image".into()),
            AppError::NotFound("missing".into()),
        ] {
            let res = err.into_response();
            assert_eq!(res.headers().get(CACHE_CONTROL).unwrap(), "no-store");
        }
    }
}
