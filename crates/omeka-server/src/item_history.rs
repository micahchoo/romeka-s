//! `GET /api/romeka/items/{id}/history`: an item's history entries, newest first. Upstream has
//! none. `POST /api/romeka/items/{id}/history/{entry}/put-back` puts one change of an entry back.
//! The rules live in `omeka_api::read::item_history` and `omeka_api::write::put_back`; a handler
//! authenticates and copies the answer onto the wire.

use axum::Router;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, Uri, header};
use axum::response::Response;
use axum::routing::{get, post};
use omeka_api::read::item_history;
use omeka_api::write::put_back;

use crate::AppState;

pub(crate) fn router() -> Router<AppState> {
    Router::new()
        .route("/api/romeka/items/{id}/history", get(history))
        .route(
            "/api/romeka/items/{id}/history/{entry}/put-back",
            post(back),
        )
}

async fn back(
    State(state): State<AppState>,
    Path((id, entry)): Path<(String, String)>,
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
        Ok(api) => crate::finish(put_back::put_back(&api, &id, &entry, &body.0).await),
        Err(error) => crate::error_response(error),
    }
}

async fn history(
    State(state): State<AppState>,
    Path(id): Path<String>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let mut response = match crate::open(&state, &uri, &headers).await {
        Ok(api) => crate::finish(item_history::item_history(&api, &id).await),
        Err(error) => crate::error_response(error),
    };
    // Every item write adds an entry, and the answer is one caller's view.
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}
