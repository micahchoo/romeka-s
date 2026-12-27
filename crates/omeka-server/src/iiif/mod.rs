//! The IIIF routes: the viewer page, the Presentation 3 documents for the
//! site's own items and item sets, the Image API over their stored images, and
//! the Content Search 2.0 service over their notes.
//!
//! - `GET /iiif-viewer?url=&mirador_config=` is upstream's viewer route
//!   (`routes.config.php:370-379`), rendered by [`omeka_site::iiif_viewer`].
//! - `GET /iiif/3/item/<id>/manifest`, `GET /iiif/3/media/<id>/manifest` and
//!   `GET /iiif/3/item-set/<id>/collection` ([`manifest`]),
//!   `GET /iiif/image/3/<media>/...` ([`image`]) and
//!   `GET /iiif/search/2/item/<id>?q=` ([`search`]) are Romeka additions;
//!   upstream needs the IIIF Server module for them.
//!
//! A canvas references its media's annotation page only when the caller may
//! read at least one note on that media, which the annotation service decides.
//!
//! Every document is read through the API as the caller of a public page
//! reads it: the session cookie or no one, never a key in the query, so a
//! private item or media is a 404 to a visitor exactly as its `/s/` page is.
//! The documents are fetched from other origins by viewers, so they answer
//! with `Access-Control-Allow-Origin: *`. That shares no private document,
//! because a cross-origin fetch carries no cookie.

mod decodes;
mod extent;
mod image;
mod manifest;
mod search;

use std::collections::HashMap;

use axum::Router;
use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::Response;
use axum::routing::get;
use futures_util::StreamExt as _;
use omeka_api::annotation::{Annotations, Iris, MEASURED_AT_ONCE};
use omeka_api::auth::Actor;
use omeka_api::read::{Api, Params};
use omeka_db::ids::{ItemId, MediaId};
use serde::Deserialize;
use serde_json::Value;

use crate::AppState;

pub(crate) use decodes::Decodes;
pub(crate) use extent::Extents;

/// The viewer page's policy. Mirador and its starter come from this origin and
/// no inline script runs. Mirador styles itself through injected `<style>`
/// elements, so inline styles are allowed. A manifest and its images may live
/// on any https origin, which is what a remote manifest needs.
const VIEWER_CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; \
     img-src 'self' https: data: blob:; connect-src 'self' https:; font-src 'self' data:; \
     frame-ancestors 'self'; base-uri 'none'; form-action 'none'";

/// The media type of a Presentation 3 document.
pub(crate) const PRESENTATION_TYPE: &str =
    "application/ld+json;profile=\"http://iiif.io/api/presentation/3/context.json\"";

/// The IIIF routes, mounted into [`crate::build_router`].
pub(crate) fn router() -> Router<AppState> {
    Router::new()
        .route("/iiif-viewer", get(viewer))
        .route("/iiif/3/item/{id}/manifest", get(item_manifest))
        .route("/iiif/3/media/{id}/manifest", get(media_manifest))
        .route("/iiif/3/item-set/{id}/collection", get(item_set_collection))
        .route("/iiif/search/2/item/{id}", get(search::item_search))
        .route("/iiif/image/3/{media}/info.json", get(image::info))
        .route(
            "/iiif/image/3/{media}/{region}/{size}/{rotation}/{file}",
            get(image::image),
        )
}

#[derive(Deserialize)]
struct ViewerQuery {
    url: Option<String>,
    mirador_config: Option<String>,
}

/// `IiifViewerController::indexAction`.
async fn viewer(Query(query): Query<ViewerQuery>) -> Response {
    let config = omeka_site::iiif_viewer::mirador_config(
        query.url.as_deref(),
        query.mirador_config.as_deref(),
    );
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .header("content-security-policy", VIEWER_CSP)
        .body(Body::from(omeka_site::iiif_viewer::viewer_page(
            &config, "/assets",
        )))
        .unwrap_or_else(|_| crate::empty_internal_error())
}

/// `GET /iiif/3/item/<id>/manifest`.
async fn item_manifest(
    State(state): State<AppState>,
    Path(id): Path<u64>,
    headers: HeaderMap,
) -> Response {
    let Some(api) = visitor_api(&state, &headers).await else {
        return crate::empty_internal_error();
    };
    let Some(item) = read(&api, "items", id).await else {
        return not_found();
    };
    let rows = item_media(&api, id, &member_ids(&item, "o:media")).await;
    let canvases: Vec<_> = rows
        .iter()
        .map(|row| image::canvas_media(&state, row))
        .collect();
    let mut media: Vec<manifest::CanvasMedia> = futures_util::stream::iter(canvases)
        .buffered(MEASURED_AT_ONCE)
        .filter_map(std::future::ready)
        .collect()
        .await;
    let iris = Iris::new(state.base.as_str());
    if let Err(response) = attach_pages(&state, &api, &iris, &mut media).await {
        return *response;
    }
    let manifest_id = iris.item_manifest(ItemId(id));
    document(&manifest::item_manifest(
        &manifest_id,
        &item,
        &media,
        &iris.search(ItemId(id)),
    ))
}

/// `GET /iiif/3/media/<id>/manifest`: the item manifest's canvas for one media,
/// alone. A kind with no canvas, or a remote service with no size, is a 404.
async fn media_manifest(
    State(state): State<AppState>,
    Path(id): Path<u64>,
    headers: HeaderMap,
) -> Response {
    let Some(api) = visitor_api(&state, &headers).await else {
        return crate::empty_internal_error();
    };
    let Some(media) = read(&api, "media", id).await else {
        return not_found();
    };
    let Some(item_id) = media
        .get("o:item")
        .and_then(|item| item.get("o:id"))
        .and_then(Value::as_u64)
    else {
        return not_found();
    };
    let Some(item) = read(&api, "items", item_id).await else {
        return not_found();
    };
    let Some(canvas) = image::canvas_media(&state, &media)
        .await
        .filter(manifest::paints)
    else {
        return not_found();
    };
    let iris = Iris::new(state.base.as_str());
    let mut canvas = canvas;
    if let Err(response) =
        attach_pages(&state, &api, &iris, std::slice::from_mut(&mut canvas)).await
    {
        return *response;
    }
    let manifest_id = iris.media_manifest(MediaId(id));
    let item_manifest_id = iris.item_manifest(ItemId(item_id));
    document(&manifest::media_manifest(
        &manifest_id,
        &item_manifest_id,
        &item,
        &canvas,
    ))
}

/// Reference each media's annotation page from its canvas when the caller may
/// read at least one note on that media. A media with none keeps its manifest
/// byte for byte as it was before annotations existed.
async fn attach_pages(
    state: &AppState,
    api: &Api<'_>,
    iris: &Iris,
    media: &mut [manifest::CanvasMedia],
) -> Result<(), Box<Response>> {
    let ids: Vec<MediaId> = media.iter().map(|canvas| MediaId(canvas.id)).collect();
    let annotations = Annotations::new(api, state.extents.as_ref());
    let counts = annotations.counts(&ids).await.map_err(|error| {
        tracing::error!(%error, "a manifest could not count the notes of its media");
        Box::new(crate::empty_internal_error())
    })?;
    for canvas in media {
        let media_id = MediaId(canvas.id);
        if counts.get(&media_id).copied().unwrap_or(0) > 0 {
            canvas.annotation_page = Some(iris.page(media_id, None));
        }
    }
    Ok(())
}

/// `GET /iiif/3/item-set/<id>/collection`: one manifest per item the caller
/// may see, in id order.
async fn item_set_collection(
    State(state): State<AppState>,
    Path(id): Path<u64>,
    headers: HeaderMap,
) -> Response {
    let Some(api) = visitor_api(&state, &headers).await else {
        return crate::empty_internal_error();
    };
    let Some(item_set) = read(&api, "item_sets", id).await else {
        return not_found();
    };
    let base = state.base.as_str();
    let params = Params::from_decoded(vec![("item_set_id".to_string(), id.to_string())]);
    let Ok(titles) = api.item_titles(&params).await else {
        return crate::empty_internal_error();
    };
    let items: Vec<(String, Option<String>)> = titles
        .into_iter()
        .map(|(item, title)| (format!("{base}/iiif/3/item/{}/manifest", item.0), title))
        .collect();
    let collection_id = format!("{base}/iiif/3/item-set/{id}/collection");
    document(&manifest::item_set_collection(
        &collection_id,
        &item_set,
        &items,
    ))
}

/// The read surface for the request's session, or a visitor's when it has
/// none. `None` only when the session store fails.
async fn visitor_api<'a>(state: &'a AppState, headers: &HeaderMap) -> Option<Api<'a>> {
    let actor = crate::session_actor(state, headers)
        .await
        .ok()?
        .unwrap_or_else(Actor::anonymous);
    Api::load_with_store(
        &state.pool,
        state.base.clone(),
        actor,
        Some(state.store.clone()),
    )
    .await
    .ok()
}

/// One member's representation, `None` when the caller may not see it.
async fn read(api: &Api<'_>, resource: &str, id: u64) -> Option<Value> {
    let answer = api.read_member(resource, &id.to_string()).await.ok()?;
    if answer.status != StatusCode::OK {
        return None;
    }
    serde_json::from_str(&answer.body).ok()
}

/// The representations of an item's media that the caller may see, in the order of `ids`.
///
/// One search reads them together. It answers in id order and 25 rows at a time unless told
/// otherwise, so its rows are mapped by id. An id it does not return is read alone.
async fn item_media(api: &Api<'_>, item: u64, ids: &[u64]) -> Vec<Value> {
    let mut found: HashMap<u64, Value> = HashMap::new();
    if ids.len() > 1 {
        let params = Params::from_decoded(vec![
            ("item_id".to_string(), item.to_string()),
            ("per_page".to_string(), ids.len().to_string()),
        ]);
        if let Ok(answer) = api.search("media", &params).await {
            let rows: Vec<Value> = serde_json::from_str(&answer.body).unwrap_or_default();
            found.extend(
                rows.into_iter()
                    .filter_map(|row| Some((row.get("o:id")?.as_u64()?, row))),
            );
        }
    }
    let mut media = Vec::with_capacity(ids.len());
    for id in ids {
        let row = match found.remove(id) {
            Some(row) => Some(row),
            None => read(api, "media", *id).await,
        };
        media.extend(row);
    }
    media
}

/// The `o:id` of every reference in a list member such as `o:media`.
fn member_ids(resource: &Value, key: &str) -> Vec<u64> {
    resource
        .get(key)
        .and_then(Value::as_array)
        .map(|refs| {
            refs.iter()
                .filter_map(|reference| reference.get("o:id").and_then(Value::as_u64))
                .collect()
        })
        .unwrap_or_default()
}

fn document(document: &Value) -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, PRESENTATION_TYPE)
        .header(
            header::ACCESS_CONTROL_ALLOW_ORIGIN,
            HeaderValue::from_static("*"),
        )
        .body(Body::from(document.to_string()))
        .unwrap_or_else(|_| crate::empty_internal_error())
}

fn not_found() -> Response {
    crate::document_response(
        StatusCode::NOT_FOUND,
        &omeka_api::errors::ErrorDocument::general(omeka_api::messages::NOT_FOUND),
    )
}
