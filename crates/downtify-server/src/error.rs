//! The HTTP error type and how it becomes a response.
//!
//! Mirrors the shapes the FastAPI app returns: a JSON `{"detail": ...}` body
//! for most failures, a `401` that always carries
//! `WWW-Authenticate: Bearer realm="Downtify"`, and the Trash hand-off's `409`
//! `{"code": "trash_confirmation_required"}` (see
//! `api-contracts/01-system-health-and-conventions.md` §"Denial behaviour").

use axum::Json;
use axum::http::header::WWW_AUTHENTICATE;
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use downtify_core::scopes::AUTH_REALM;
use serde_json::json;

/// Every failure a handler can report.
#[derive(Debug)]
pub enum ApiError {
    /// `400` — the request was understood but is not acceptable.
    BadRequest(String),
    /// `401` — no principal, or a revoked device token.
    Unauthorized(String),
    /// `403` — a held scope below the one the route needs.
    Forbidden(String),
    /// `404` — the file or ticket does not exist.
    NotFound(String),
    /// `409` — a conflict, optionally with a machine-readable `code`.
    Conflict {
        /// The human-readable message (`detail`).
        detail: String,
        /// The machine-readable code the client branches on, if any.
        code: Option<&'static str>,
    },
    /// `413` — a selection bigger than the documented cap.
    PayloadTooLarge(String),
    /// `429` — too many attempts; carries `Retry-After`.
    TooManyRequests {
        /// The human-readable message (`detail`).
        detail: String,
        /// Seconds the client must wait (`Retry-After`).
        retry_after: i64,
    },
    /// `502` — an upstream dependency (YouTube) answered badly, so a save
    /// that reached it could not be completed.
    BadGateway(String),
    /// `503` — an upstream dependency (YouTube, the streaming cache) is not
    /// ready to answer, but the request itself was fine.
    ServiceUnavailable(String),
    /// `500` — an unexpected failure.
    Internal(String),
}

impl ApiError {
    /// A `409` with the Trash hand-off code (`trash_confirmation_required`).
    pub fn trash_confirmation_required() -> Self {
        ApiError::Conflict {
            detail: "Trash is enabled: delete through the Trash view".into(),
            code: Some("trash_confirmation_required"),
        }
    }

    /// A `429` (`_too_many`): the same message every time, with `Retry-After`.
    pub fn too_many(retry_after: i64) -> Self {
        ApiError::TooManyRequests {
            detail: "Too many attempts. Try again later.".into(),
            retry_after,
        }
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ApiError::BadRequest(m)
            | ApiError::Unauthorized(m)
            | ApiError::Forbidden(m)
            | ApiError::NotFound(m)
            | ApiError::Internal(m)
            | ApiError::BadGateway(m)
            | ApiError::ServiceUnavailable(m)
            | ApiError::PayloadTooLarge(m) => f.write_str(m),
            ApiError::Conflict { detail, .. } => f.write_str(detail),
            ApiError::TooManyRequests { detail, .. } => f.write_str(detail),
        }
    }
}

impl std::error::Error for ApiError {}

impl From<std::io::Error> for ApiError {
    fn from(err: std::io::Error) -> Self {
        ApiError::Internal(err.to_string())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, body) = match self {
            ApiError::BadRequest(m) => (StatusCode::BAD_REQUEST, json!({ "detail": m })),
            ApiError::Unauthorized(m) => (StatusCode::UNAUTHORIZED, json!({ "detail": m })),
            ApiError::Forbidden(m) => (StatusCode::FORBIDDEN, json!({ "detail": m })),
            ApiError::NotFound(m) => (StatusCode::NOT_FOUND, json!({ "detail": m })),
            ApiError::Conflict { detail, code } => (
                StatusCode::CONFLICT,
                match code {
                    Some(code) => json!({ "detail": detail, "code": code }),
                    None => json!({ "detail": detail }),
                },
            ),
            ApiError::PayloadTooLarge(m) => (StatusCode::PAYLOAD_TOO_LARGE, json!({ "detail": m })),
            ApiError::BadGateway(m) => (StatusCode::BAD_GATEWAY, json!({ "detail": m })),
            ApiError::ServiceUnavailable(m) => {
                (StatusCode::SERVICE_UNAVAILABLE, json!({ "detail": m }))
            }
            ApiError::TooManyRequests {
                detail,
                retry_after,
            } => {
                let mut response = (
                    StatusCode::TOO_MANY_REQUESTS,
                    Json(json!({ "detail": detail })),
                )
                    .into_response();
                if let Ok(value) = HeaderValue::from_str(&retry_after.max(0).to_string()) {
                    response
                        .headers_mut()
                        .insert(axum::http::header::RETRY_AFTER, value);
                }
                return response;
            }
            ApiError::Internal(m) => {
                tracing::error!("internal error: {m}");
                (StatusCode::INTERNAL_SERVER_ERROR, json!({ "detail": m }))
            }
        };

        let mut response = (status, Json(body)).into_response();
        // A denial is never cached (`_deny` sets `no-store`), so a client that
        // has just signed in is not served the old `401`/`403` from its cache.
        response.headers_mut().insert(
            axum::http::header::CACHE_CONTROL,
            HeaderValue::from_static("no-store"),
        );
        if status == StatusCode::UNAUTHORIZED {
            // A rebuild MUST send the realm on every 401 so a client knows to
            // sign in (api-contracts/01 §"Denial behaviour").
            let value = HeaderValue::from_str(&format!("Bearer realm=\"{AUTH_REALM}\""))
                .expect("realm header is valid");
            response.headers_mut().insert(WWW_AUTHENTICATE, value);
        }
        response
    }
}

/// The handler result type used across the file and system routes.
pub type ApiResult<T> = std::result::Result<T, ApiError>;
