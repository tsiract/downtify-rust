//! Count served bytes per response.
//!
//! `TrafficMiddleware` in `downtify/web/app.py` runs *inside* auth, so it sees
//! the resolved principal; it totals the bytes a user has been served. This
//! slice keeps the running total (the per-user breakdown belongs to the
//! accounts slice).

use axum::extract::{Request, State};
use axum::http::header::CONTENT_LENGTH;
use axum::middleware::Next;
use axum::response::Response;

use crate::state::AppState;

/// Add each response's declared length to the served-bytes counter.
pub async fn middleware(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let response = next.run(request).await;
    if let Some(length) = response
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
    {
        state.add_served_bytes(length);
    }
    response
}
