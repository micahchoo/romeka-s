//! `POST /api/romeka/fields`: the archive's own field with a label, made when there is none
//! (`omeka_api::local_fields`). The admin's "Create a new field" calls it. Upstream has no such route.

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, Uri};
use axum::response::Response;
use axum::routing::post;

use crate::AppState;

pub(crate) fn router() -> Router<AppState> {
    Router::new().route("/api/romeka/fields", post(field))
}

async fn field(
    State(state): State<AppState>,
    uri: Uri,
    headers: HeaderMap,
    body: crate::limits::Payload,
) -> Response {
    if !crate::content_type_is_json(&headers) {
        return crate::error_response(omeka_api::write::body::content_type_error(
            crate::media_type(&headers),
        ));
    }
    match crate::open(&state, &uri, &headers).await {
        Ok(api) => crate::finish(omeka_api::local_fields::field(api, &body.0).await),
        Err(error) => crate::error_response(error),
    }
}
