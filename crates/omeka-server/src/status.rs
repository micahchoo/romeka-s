//! `GET /api/romeka/status`: the backup, the stored files and the jobs, one state for each
//! (`omeka_api::status`), for the two administrator roles. Upstream has no such route.
//!
//! `PUT /api/romeka/status/backup` with `{"elsewhere": true}` records that the backups are made
//! another way, and `false` takes it back. It answers the new status.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, Uri, header};
use axum::response::Response;
use axum::routing::{get, put};
use omeka_api::errors::ApiError;
use omeka_api::messages;
use omeka_api::read::{Api, ApiResponse};
use omeka_api::status::{self, Files};
use serde::Deserialize;

use crate::AppState;

/// How long a good look at the store is kept. A store that lost files is looked at each time, so the
/// line goes as soon as they are back.
const KEPT: Duration = Duration::from_secs(60 * 60);

/// The last good look at the store.
#[derive(Clone, Default)]
pub(crate) struct LastLook(Arc<Mutex<Option<(Instant, Files)>>>);

impl LastLook {
    fn fresh(&self) -> Option<Files> {
        let last = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        last.as_ref()
            .filter(|(at, _)| at.elapsed() < KEPT)
            .map(|(_, files)| files.clone())
    }

    fn keep(&self, files: &Files) {
        let good = matches!(files, Files::Good { .. });
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) =
            good.then(|| (Instant::now(), files.clone()));
    }
}

pub(crate) fn router() -> Router<AppState> {
    Router::new()
        .route("/api/romeka/status", get(read))
        .route("/api/romeka/status/backup", put(backup))
}

async fn read(State(state): State<AppState>, uri: Uri, headers: HeaderMap) -> Response {
    let result = async {
        administrator(&crate::open(&state, &uri, &headers).await?)?;
        document(&state).await
    }
    .await;
    no_store(crate::finish(result))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Elsewhere {
    elsewhere: bool,
}

async fn backup(
    State(state): State<AppState>,
    uri: Uri,
    headers: HeaderMap,
    body: crate::limits::Payload,
) -> Response {
    let result = async {
        administrator(&crate::open(&state, &uri, &headers).await?)?;
        let Elsewhere { elsewhere } = serde_json::from_slice(&body.0)
            .map_err(|_| ApiError::bad_request(messages::BAD_REQUEST))?;
        status::set_elsewhere(&state.pool, elsewhere)
            .await
            .map_err(ApiError::internal)?;
        document(&state).await
    }
    .await;
    no_store(crate::finish(result))
}

fn administrator(api: &Api<'_>) -> Result<(), ApiError> {
    if api.actor().is_admin() {
        Ok(())
    } else {
        Err(ApiError::PermissionDenied {
            message: messages::SETTINGS_DENIED.to_string(),
        })
    }
}

async fn document(state: &AppState) -> Result<ApiResponse, ApiError> {
    let files = match state.last_look.fresh() {
        Some(files) => files,
        None => {
            let files = status::files(&state.pool, &state.store).await?;
            state.last_look.keep(&files);
            files
        }
    };
    let status = status::read(&state.pool, files).await?;
    Ok(ApiResponse::document(
        serde_json::to_string(&status).map_err(ApiError::internal)?,
    ))
}

fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}
