//! The bulk change routes (`/api/romeka/bulk`). Upstream has none: its batch edit is a
//! server-rendered form that dispatches `BatchUpdate`.
//!
//! The rules live in `omeka_api::bulk`; these handlers authenticate, call one entry point, hand a
//! composed job to the process's [`crate::JobDispatch`], and copy the answer onto the wire. A 409
//! carries `code` (`cannotRun`, `expired`, `cannotUndo`, `notRunning`, `purged`) and the run's
//! `status`, so the admin branches on the code.
//!
//! The trash of a bulk delete empties itself: each read of the recent list starts a purge of the
//! trash older than `romeka_trash_days` in the background, as the server's start does, and an
//! administrator can empty all of it now (`POST /api/romeka/bulk/trash/purge`).

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::Response;
use axum::routing::{get, post};
use omeka_api::bulk::{self, BulkError, PurgeScope, Purged};
use omeka_api::errors::ApiError;
use omeka_db::DbPool;
use omeka_db::ids::JobId;
use omeka_db::repos::{BulkRepo, JobRepo};
use omeka_db::rows::BulkRow;
use omeka_db::with_db;
use omeka_media::store::Store;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::Mutex;

use crate::{AppState, JobDispatch};

pub(crate) fn router() -> Router<AppState> {
    Router::new()
        .route("/api/romeka/bulk", get(list).post(preview))
        .route("/api/romeka/bulk/{id}", get(show))
        .route("/api/romeka/bulk/{id}/run", post(run))
        .route("/api/romeka/bulk/{id}/stop", post(stop))
        .route("/api/romeka/bulk/{id}/undo/preview", post(undo_preview))
        .route("/api/romeka/bulk/{id}/undo", post(undo))
        .route("/api/romeka/bulk/trash/purge", post(empty_trash))
}

/// Empty the trash of every bulk delete older than the trash days, logging what it did. The
/// server runs it at start and after each read of the recent list.
pub async fn purge_due_trash(pool: &DbPool, store: &Arc<dyn Store>) {
    match bulk::purge(pool, store, PurgeScope::Due).await {
        Ok(purged) => {
            if let Some(reason) = &purged.first_failure {
                tracing::warn!(
                    failed = purged.failed,
                    "cannot empty all of the bulk trash, the next purge tries again: {reason}"
                );
            }
            log_purged(purged);
        }
        Err(error) => tracing::warn!("cannot empty the bulk trash: {error}"),
    }
}

fn log_purged(purged: Purged) {
    let emptied = Purged {
        failed: 0,
        first_failure: None,
        ..purged
    };
    if emptied != Purged::default() {
        tracing::info!(
            runs = emptied.runs,
            items = emptied.items,
            media = emptied.media,
            item_sets = emptied.item_sets,
            "emptied bulk trash"
        );
    }
}

/// Settle every bulk run whose worker died: a run stops, an undo is left partly undone. Either one
/// goes on with a new click, and by itself after a restart ([`resume_bulk_runs`]).
pub async fn settle_bulk_runs(pool: &DbPool) {
    match with_db!(pool, |db| BulkRepo::new(db).settle_dead().await) {
        Ok(settled) if !settled.is_empty() => {
            tracing::info!(runs = ?settled, "settled bulk runs whose worker died");
        }
        Ok(_) => {}
        Err(error) => tracing::warn!("cannot settle dead bulk runs: {error}"),
    }
}

/// Go on with each bulk run that a restart cut short, then return once no run that worked at the
/// call is still unproven: its worker counts as dead when its heartbeat is old, which takes two
/// minutes. `every` is how long it waits between looks. A run that somebody stopped stays stopped,
/// and one that is cut again waits for the next start.
pub async fn resume_bulk_runs(pool: &DbPool, jobs: &Arc<dyn JobDispatch>, every: Duration) {
    let mut cut = match with_db!(pool, |db| BulkRepo::new(db).working().await) {
        Ok(working) => working,
        Err(error) => {
            tracing::warn!("cannot read the bulk runs at work: {error}");
            return;
        }
    };
    while !cut.is_empty() {
        settle_bulk_runs(pool).await;
        let mut unproven = Vec::new();
        for run in cut {
            match with_db!(pool, |db| BulkRepo::new(db).get(run.id).await) {
                Ok(Some(now)) if now.job_id == run.job_id && now.status == run.status => {
                    unproven.push(run);
                }
                Ok(Some(now)) if now.job_id == run.job_id && died(pool, &run, &now).await => {
                    go_on(pool, jobs, &run).await;
                }
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(run = run.id.0, "cannot read the bulk run: {error}");
                    unproven.push(run);
                }
            }
        }
        cut = unproven;
        if !cut.is_empty() {
            tokio::time::sleep(every).await;
        }
    }
}

/// Whether `run` came to rest as `now` because its worker died: its job then ended in an error. A
/// job that a person stopped ends well.
async fn died(pool: &DbPool, run: &BulkRow, now: &BulkRow) -> bool {
    let Some(job) = run
        .job_id
        .filter(|_| Some(now.status) == run.status.when_dead())
    else {
        return false;
    };
    let status = with_db!(pool, |db| JobRepo::new(db).status(job).await);
    matches!(status, Ok(Some(status)) if status == "error")
}

async fn go_on(pool: &DbPool, jobs: &Arc<dyn JobDispatch>, run: &BulkRow) {
    match bulk::go_on(pool, run).await {
        Ok(Some(job)) => {
            if let Err(error) = jobs.start(job) {
                let _ = with_db!(pool, |db| JobRepo::new(db)
                    .append_log(job, &error.to_string())
                    .await);
                let _ = with_db!(pool, |db| JobRepo::new(db).finish(job, "error").await);
                tracing::warn!(run = run.id.0, "cannot go on with the bulk run: {error}");
                return;
            }
            tracing::info!(run = run.id.0, job = job.0, "went on with the bulk run");
        }
        Ok(None) => {}
        Err(error) => tracing::warn!(run = run.id.0, "cannot go on with the bulk run: {error}"),
    }
}

type Answer = Result<Response, BulkError>;

fn answer(result: Answer) -> Response {
    result.unwrap_or_else(|error| match error {
        BulkError::Api(error) => crate::error_response(error),
        BulkError::Conflict {
            code,
            message,
            status,
        } => json_response(
            StatusCode::CONFLICT,
            &json!({
                "errors": { "error": message },
                "code": code,
                "status": status.as_str(),
            }),
        ),
    })
}

fn json_response<T: Serialize>(status: StatusCode, body: &T) -> Response {
    match serde_json::to_vec(body) {
        Ok(bytes) => Response::builder()
            .status(status)
            .header(header::CONTENT_TYPE, crate::JSONLD_CONTENT_TYPE)
            .body(Body::from(bytes))
            .unwrap_or_else(|_| crate::empty_internal_error()),
        Err(_) => crate::empty_internal_error(),
    }
}

fn require_json(headers: &HeaderMap) -> Result<(), BulkError> {
    if crate::content_type_is_json(headers) {
        return Ok(());
    }
    Err(BulkError::Api(omeka_api::write::body::content_type_error(
        crate::media_type(headers),
    )))
}

/// `POST /api/romeka/bulk {query, change}`: 201 with the preview of the run it wrote.
async fn preview(
    State(state): State<AppState>,
    uri: Uri,
    headers: HeaderMap,
    body: crate::limits::Payload,
) -> Response {
    answer(
        async {
            require_json(&headers)?;
            let api = crate::open(&state, &uri, &headers).await?;
            let preview = bulk::preview::preview(&api, &body.0).await?;
            Ok(json_response(StatusCode::CREATED, &preview))
        }
        .await,
    )
}

async fn list(State(state): State<AppState>, uri: Uri, headers: HeaderMap) -> Response {
    let answered = answer(
        async {
            let api = crate::open(&state, &uri, &headers).await?;
            Ok(json_response(StatusCode::OK, &bulk::list(&api).await?))
        }
        .await,
    );
    let (pool, store) = (state.pool.clone(), state.store.clone());
    let turn = state.emptying.turn.clone();
    tokio::spawn(async move {
        // A purge at work takes this one's records too.
        if let Ok(_turn) = turn.try_lock() {
            purge_due_trash(&pool, &store).await;
        }
    });
    answered
}

/// `POST /api/romeka/bulk/trash/purge`: an administrator empties every trash at rest now and
/// reads `{runs, items, media, itemSets}`. When that takes long, the answer is a 202 with
/// `{stillEmptying: true}`, before the request's own time is over, and the work goes on.
async fn empty_trash(State(state): State<AppState>, uri: Uri, headers: HeaderMap) -> Response {
    answer(
        async {
            let api = crate::open(&state, &uri, &headers).await?;
            let mut emptying = bulk::empty_trash(&api, state.emptying.turn.clone())?;
            let ended = tokio::time::timeout(state.emptying.answer_in, &mut emptying).await;
            let Ok(ended) = ended else {
                tokio::spawn(async move {
                    match emptying.await {
                        Ok(Ok(purged)) => log_purged(purged),
                        Ok(Err(error)) => tracing::warn!("cannot empty all of the trash: {error}"),
                        Err(error) => tracing::warn!("cannot empty the trash: {error}"),
                    }
                });
                let going = json!({ "stillEmptying": true });
                return Ok(json_response(StatusCode::ACCEPTED, &going));
            };
            let purged = ended.map_err(ApiError::internal)??;
            Ok(json_response(StatusCode::OK, &purged))
        }
        .await,
    )
}

/// How the trash is emptied on request.
#[derive(Clone)]
pub(crate) struct Emptying {
    /// Held by the request or the read of the list that empties the trash now.
    turn: Arc<Mutex<()>>,
    /// How long a request waits for the end before it says that the work goes on.
    answer_in: Duration,
}

impl Emptying {
    pub(crate) fn within(request_timeout: Duration) -> Self {
        Self {
            turn: Arc::default(),
            answer_in: (request_timeout / 2).min(Duration::from_secs(10)),
        }
    }
}

async fn show(
    State(state): State<AppState>,
    Path(id): Path<String>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    answer(
        async {
            let api = crate::open(&state, &uri, &headers).await?;
            Ok(json_response(StatusCode::OK, &bulk::show(&api, &id).await?))
        }
        .await,
    )
}

async fn run(
    State(state): State<AppState>,
    Path(id): Path<String>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    answer(
        async {
            let api = crate::open(&state, &uri, &headers).await?;
            let job = bulk::run(&api, &id).await?;
            start_job(&state, job).await
        }
        .await,
    )
}

async fn stop(
    State(state): State<AppState>,
    Path(id): Path<String>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    answer(
        async {
            let api = crate::open(&state, &uri, &headers).await?;
            bulk::stop(&api, &id).await?;
            Ok(json_response(StatusCode::ACCEPTED, &json!({})))
        }
        .await,
    )
}

async fn undo_preview(
    State(state): State<AppState>,
    Path(id): Path<String>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    answer(
        async {
            let api = crate::open(&state, &uri, &headers).await?;
            let preview = bulk::undo_preview(&api, &id).await?;
            Ok(json_response(StatusCode::OK, &preview))
        }
        .await,
    )
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct UndoBody {
    #[serde(default)]
    force: bool,
}

async fn undo(
    State(state): State<AppState>,
    Path(id): Path<String>,
    uri: Uri,
    headers: HeaderMap,
    body: crate::limits::Payload,
) -> Response {
    answer(
        async {
            let request: UndoBody = if body.0.is_empty() {
                UndoBody::default()
            } else {
                require_json(&headers)?;
                serde_json::from_slice(&body.0).map_err(|error| {
                    ApiError::bad_request(omeka_api::messages::import_request_unreadable(error))
                })?
            };
            let api = crate::open(&state, &uri, &headers).await?;
            let job = bulk::undo(&api, &id, request.force).await?;
            start_job(&state, job).await
        }
        .await,
    )
}

/// Hand the job to the runner and answer `{jobId}`. A start that fails ends the job `error`;
/// the run's heartbeat then goes stale and a reader settles it.
async fn start_job(state: &AppState, job: JobId) -> Answer {
    if let Err(error) = state.jobs.start(job) {
        let repo_error = |error: omeka_db::DbError| BulkError::from(error);
        with_db!(&state.pool, |db| JobRepo::new(db)
            .append_log(job, &error.to_string())
            .await)
        .map_err(repo_error)?;
        with_db!(&state.pool, |db| JobRepo::new(db)
            .finish(job, "error")
            .await)
        .map_err(repo_error)?;
        return Err(BulkError::Api(ApiError::internal(error)));
    }
    Ok(json_response(StatusCode::OK, &json!({ "jobId": job.0 })))
}
