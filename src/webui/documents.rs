//! Web UI API for attached PDF and Word files (see crate::documents).

use super::*;
use crate::documents;
use axum::extract::rejection::BytesRejection;

pub fn routes() -> axum::Router<Shared> {
    axum::Router::new().route("/api/extract-text", post(extract).layer(axum::extract::DefaultBodyLimit::max(documents::MAX_BYTES)))
}

/// The body is the file. When the page gives up waiting, this is dropped and the work ends.
async fn extract(body: Result<axum::body::Bytes, BytesRejection>) -> Response {
    match body {
        Ok(b) => match documents::extract(b.to_vec()).await {
            Ok(doc) => Json(doc).into_response(),
            Err(e) => err(StatusCode::UNPROCESSABLE_ENTITY, e),
        },
        Err(e) if e.status() == StatusCode::PAYLOAD_TOO_LARGE => err(StatusCode::PAYLOAD_TOO_LARGE, documents::too_large()),
        Err(e) => err(e.status(), e.body_text()),
    }
}
