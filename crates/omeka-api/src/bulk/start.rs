//! Run, stop and undo: the requests that move a run between states. A start answers the job it
//! composed; the server hands that job to its runner.

use chrono::Utc;
use omeka_db::DbPool;
use omeka_db::ids::{BulkId, JobId, UserId};
use omeka_db::repos::{BulkRepo, JobRepo, PREVIEW_LASTS};
use omeka_db::rows::{BulkPhase, BulkRow, BulkStatus, NewJob};
use omeka_db::with_db;
use serde_json::json;

use super::access::{denied, holds, load};
use super::change::BulkChange;
use super::preview::check;
use super::scope::Scope;
use super::{BulkError, RUN_JOB, UNDO_JOB};
use crate::errors::ApiError;
use crate::messages;
use crate::read::Api;

/// `POST /api/romeka/bulk/{id}/run`: start the run its maker previewed, or go on with one that
/// stopped or failed. The rights and the change are checked again, as they may have changed.
///
/// # Errors
/// 404 for a run the caller may not read, 403 for an administrator's start of another
/// person's run or a right lost since; 409 `cannotRun` for a run in another
/// state, `expired` for a preview older than ten minutes.
pub async fn run(api: &Api<'_>, raw: &str) -> Result<JobId, BulkError> {
    let row = load(api, raw, true).await?;
    if !row.status.may_run() {
        return Err(cannot_run(row.status));
    }
    if row.status == BulkStatus::Previewed && Utc::now().naive_utc() - row.created > PREVIEW_LASTS {
        return Err(BulkError::conflict(
            "expired",
            messages::BULK_EXPIRED,
            row.status,
        ));
    }
    let right = Scope::of(&row.query)?.right(row.kind);
    if !holds(api.actor(), right) {
        return Err(denied(right));
    }
    let change = BulkChange::parse(&row.change).map_err(ApiError::internal)?;
    check(api, &change).await?;
    if !with_db!(api.pool(), |db| BulkRepo::new(db)
        .start(row.id, BulkPhase::Run)
        .await)?
    {
        return Err(cannot_run(row.status));
    }
    let args = json!({ "bulkId": row.id.0 });
    compose(api.pool(), row.id, api.actor().user(), RUN_JOB, Some(args)).await
}

/// `POST /api/romeka/bulk/{id}/undo {force?}`: restore every item the run changed. `force`
/// restores an item edited since the run wrote it too.
///
/// # Errors
/// 404 for a run the caller may not read, 403 for a batch right lost since; 409 `cannotUndo`
/// while it runs or once it is undone; an undone delete may be undone again, for the links that
/// waited for records that are back by now.
pub async fn undo(api: &Api<'_>, raw: &str, force: bool) -> Result<JobId, BulkError> {
    let row = load(api, raw, false).await?;
    let cannot = || BulkError::conflict("cannotUndo", messages::BULK_CANNOT_UNDO, row.status);
    if row.purged.is_some() {
        return Err(purged(row.status));
    }
    if !row.status.may_undo(row.kind) {
        return Err(cannot());
    }
    let right = Scope::of(&row.query)?.right(row.kind);
    if !holds(api.actor(), right) {
        return Err(denied(right));
    }
    if !with_db!(api.pool(), |db| BulkRepo::new(db)
        .start(row.id, BulkPhase::Undo)
        .await)?
    {
        return Err(cannot());
    }
    let args = json!({ "bulkId": row.id.0, "force": force });
    compose(api.pool(), row.id, api.actor().user(), UNDO_JOB, Some(args)).await
}

/// Go on with `cut`, a run as it was read while it worked, whose worker is dead and which is
/// settled since: the same job again, for the person who asked for it. The job reads the rights
/// itself before each chunk. `None` when the run may not start, or somebody started it already.
///
/// # Errors
/// A database failure.
pub async fn go_on(pool: &DbPool, cut: &BulkRow) -> Result<Option<JobId>, BulkError> {
    let phase = match cut.status {
        BulkStatus::Running => BulkPhase::Run,
        BulkStatus::Undoing => BulkPhase::Undo,
        _ => return Ok(None),
    };
    let Some(job) = cut.job_id else {
        return Ok(None);
    };
    let Some(job) = with_db!(pool, |db| JobRepo::new(db).get(job).await)? else {
        return Ok(None);
    };
    if !with_db!(pool, |db| BulkRepo::new(db).start(cut.id, phase).await)? {
        return Ok(None);
    }
    compose(pool, cut.id, job.owner_id, &job.class, job.args)
        .await
        .map(Some)
}

/// `POST /api/romeka/bulk/{id}/stop`: ask the job to stop after the chunk in hand.
///
/// # Errors
/// 404 for a run the caller may not read; 409 `notRunning` when no job works on it.
pub async fn stop(api: &Api<'_>, raw: &str) -> Result<(), BulkError> {
    let row = load(api, raw, false).await?;
    if with_db!(api.pool(), |db| BulkRepo::new(db)
        .request_stop(row.id)
        .await)?
    {
        return Ok(());
    }
    Err(BulkError::conflict(
        "notRunning",
        messages::BULK_NOT_RUNNING,
        row.status,
    ))
}

/// A `starting` job for the run, linked from it. The run is already working: if the job never
/// starts, its heartbeat goes stale and the server settles it.
async fn compose(
    pool: &DbPool,
    run: BulkId,
    owner_id: Option<UserId>,
    class: &str,
    args: Option<serde_json::Value>,
) -> Result<JobId, BulkError> {
    let job = with_db!(pool, |db| JobRepo::new(db)
        .create(&NewJob {
            owner_id,
            pid: None,
            status: Some("starting".to_string()),
            class: class.to_string(),
            args,
            log: None,
            started: None,
        })
        .await)?;
    with_db!(pool, |db| BulkRepo::new(db).set_job(run, job.id).await)?;
    Ok(job.id)
}

/// The 409 for a delete whose trash was emptied: nothing is left to put back.
pub(super) fn purged(status: BulkStatus) -> BulkError {
    BulkError::conflict("purged", messages::BULK_PURGED, status)
}

fn cannot_run(status: BulkStatus) -> BulkError {
    BulkError::conflict("cannotRun", messages::BULK_CANNOT_RUN, status)
}
