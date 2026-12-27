//! `romeka_media_derivative`: the queue a derivative worker drains.
//!
//! A row is queued by the media write that needs it (`omeka_api::derivatives`), claimed by one
//! worker, and settled by the same worker. Every transition is a conditional `UPDATE`, so two
//! workers cannot both own a row and a settled row is never reopened by a late claim. The claim
//! also counts `attempts`, so a row that fails twice is visible without the job log.
//!
//! An `access_copy` row is written by the create with its decision already in it. A worker claims
//! one whose tool is among the commands its install has (`Tools::derivative_commands`), so two
//! workers on one queue, a main image with `exiftool` and a tools image with `vips`, each claim the
//! rows they can make. A row waiting for a command no current worker has stays queued.
//!
//! A media delete cascades from `media`, so no path here removes a row.

use sqlx::{ColumnIndex, Decode, Encode, Executor, IntoArguments, Pool, Sqlite, Type};

use crate::DbError;
use crate::backend::Backend;
use crate::ids::{JobId, MediaId};
use crate::rows::{
    DerivativeKind, DerivativeRow, DerivativeState, NewDerivative, PlannedDerivative,
};
use crate::time;

/// Write one derivative of `media` on the caller's connection, so it can join the media's own create.
pub(super) async fn insert<DB: Backend>(
    conn: &mut DB::Connection,
    media: MediaId,
    plan: &PlannedDerivative,
) -> Result<(), DbError>
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: IntoArguments<DB>,
    for<'x> i64: Encode<'x, DB> + Type<DB>,
    for<'x> String: Encode<'x, DB> + Type<DB>,
    for<'x> Option<String>: Encode<'x, DB> + Type<DB>,
    for<'x> &'x str: Encode<'x, DB> + Type<DB>,
{
    let queued = time::now();
    let waits = matches!(
        plan.state,
        DerivativeState::Pending | DerivativeState::Running
    );
    let finished = (!waits).then_some(queued);
    sqlx::query::<DB>(
        "INSERT INTO romeka_media_derivative
             (media_id, kind, state, reason, progress, tool, queued, started, finished, attempts)
         VALUES (?, ?, ?, ?, NULL, ?, ?, NULL, ?, 0)",
    )
    .bind(super::bind_id(media))
    .bind(plan.kind.name())
    .bind(plan.state.name())
    .bind(plan.reason.clone())
    .bind(plan.tool.clone())
    .bind(time::format(queued))
    .bind(finished.map(time::format))
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Settle a running row on the caller's connection. `false` when it was not running.
async fn settle<DB: Backend>(
    conn: &mut DB::Connection,
    media: MediaId,
    kind: DerivativeKind,
    state: DerivativeState,
    reason: Option<String>,
    tool: Option<String>,
) -> Result<bool, DbError>
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: IntoArguments<DB>,
    for<'x> i64: Encode<'x, DB> + Type<DB>,
    for<'x> Option<i64>: Encode<'x, DB> + Type<DB>,
    for<'x> chrono::NaiveDateTime: Encode<'x, DB> + Type<DB>,
    for<'x> Option<String>: Encode<'x, DB> + Type<DB>,
    for<'x> &'x str: Encode<'x, DB> + Type<DB>,
{
    let progress: Option<i64> = match state {
        DerivativeState::Ready => Some(100),
        _ => None,
    };
    let done = sqlx::query::<DB>(
        "UPDATE romeka_media_derivative
         SET state = ?, reason = ?, tool = ?, finished = ?,
             progress = COALESCE(?, progress)
         WHERE media_id = ? AND kind = ? AND state = 'running'",
    )
    .bind(state.name())
    .bind(reason)
    .bind(tool)
    .bind(time::now())
    .bind(progress)
    .bind(super::bind_id(media))
    .bind(kind.name())
    .execute(&mut *conn)
    .await?;
    Ok(DB::rows_affected(&done) > 0)
}

/// `romeka_media_derivative` rows.
pub struct MediaDerivativeRepo<'a, DB: Backend = Sqlite> {
    pool: &'a Pool<DB>,
}

impl<'a, DB: Backend> MediaDerivativeRepo<'a, DB>
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: IntoArguments<DB>,
    usize: ColumnIndex<DB::Row>,
    for<'x> i64: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> Option<i64>: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> chrono::NaiveDateTime: Encode<'x, DB> + Type<DB>,
    for<'x> Option<chrono::NaiveDateTime>: Encode<'x, DB> + Type<DB>,
    for<'x> String: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> Option<String>: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> &'x str: Encode<'x, DB> + Type<DB> + ColumnIndex<DB::Row>,
{
    pub fn new(pool: &'a Pool<DB>) -> Self {
        Self { pool }
    }

    /// Queue one derivative. `false` when a row already exists for the pair, whatever its state:
    /// a create never overwrites the state an earlier attempt reached.
    pub async fn enqueue(&self, new: &NewDerivative) -> Result<bool, DbError> {
        self.plan(new, DerivativeState::Pending, None, None).await
    }

    /// Record one create-time decision: a row that is already `pending` for an access copy, or
    /// already settled. A preview kind is queued with [`Self::enqueue`]. `tool` names the command
    /// the row waits for, and `reason` the words a reader shows when there is nothing to make.
    /// `false` when a row already exists for the pair, as [`Self::enqueue`] answers.
    pub async fn plan(
        &self,
        new: &NewDerivative,
        state: DerivativeState,
        reason: Option<&str>,
        tool: Option<&str>,
    ) -> Result<bool, DbError> {
        let plan = PlannedDerivative {
            kind: new.kind,
            state,
            reason: reason.map(str::to_string),
            tool: tool.map(str::to_string),
        };
        let mut conn = self.pool.acquire().await?;
        match insert::<DB>(&mut conn, new.media_id, &plan).await {
            Ok(()) => Ok(true),
            Err(error) if error.is_unique_violation() => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// Put a failed or skipped row back in the queue. `false` when the row is ready, pending or
    /// running, which is when there is nothing to retry.
    ///
    /// A preview row's tool is the command that failed, and it is cleared. An access copy's tool is
    /// the command its plan named, which is what a worker claims it by, and it stays: a row settled
    /// `none` because this install lacked the command is retried on the install that has it.
    pub async fn retry(&self, media: MediaId, kind: DerivativeKind) -> Result<bool, DbError> {
        self.reopen(media, kind, None).await
    }

    /// [`Self::retry`] for an unattended pass: a failed row comes back only while it has been
    /// claimed fewer than `attempts` times, so an original its tool can never read stops costing a
    /// run on every pass. It stays failed, with its reason, until a person retries it. A row
    /// settled because its tool was missing was never run, and is not limited.
    pub async fn retry_within(
        &self,
        media: MediaId,
        kind: DerivativeKind,
        attempts: u32,
    ) -> Result<bool, DbError> {
        self.reopen(media, kind, Some(attempts)).await
    }

    async fn reopen(
        &self,
        media: MediaId,
        kind: DerivativeKind,
        attempts: Option<u32>,
    ) -> Result<bool, DbError> {
        let done = sqlx::query::<DB>(
            "UPDATE romeka_media_derivative
             SET state = 'pending', reason = NULL, progress = NULL,
                 tool = CASE WHEN kind = 'access_copy' THEN tool ELSE NULL END,
                 queued = ?, started = NULL, finished = NULL
             WHERE media_id = ? AND kind = ?
               AND ((state = 'failed' AND (? IS NULL OR attempts < ?))
                    OR (state = 'none'
                        AND (kind <> 'access_copy' OR tool IS NOT NULL)))",
        )
        .bind(time::now())
        .bind(super::bind_id(media))
        .bind(kind.name())
        .bind(attempts.map(i64::from))
        .bind(attempts.map(i64::from))
        .execute(self.pool)
        .await?;
        Ok(DB::rows_affected(&done) > 0)
    }

    /// Put a ready row back in the queue so a worker makes it again. The stored
    /// copy is not removed: the worker writes the new one over the same path
    /// only when its command succeeds, so a failed redo leaves the old copy
    /// where it was. `false` when the row is not ready.
    pub async fn redo(&self, media: MediaId, kind: DerivativeKind) -> Result<bool, DbError> {
        let done = sqlx::query::<DB>(
            "UPDATE romeka_media_derivative
             SET state = 'pending', reason = NULL, progress = NULL,
                 tool = CASE WHEN kind = 'access_copy' THEN tool ELSE NULL END,
                 queued = ?, started = NULL, finished = NULL, attempts = 0
             WHERE media_id = ? AND kind = ? AND state = 'ready'",
        )
        .bind(time::now())
        .bind(super::bind_id(media))
        .bind(kind.name())
        .execute(self.pool)
        .await?;
        Ok(DB::rows_affected(&done) > 0)
    }

    /// Correct the words a settled `none` access row shows, when a later
    /// decision names a different reader for the same original: a row a build
    /// before D5 wrote says a browser shows a TIFF, and the image server is what
    /// reads it. A row waiting, running, ready or failed, and a row settled
    /// because its tool is missing, keeps its words. `false` when no row
    /// changed.
    pub async fn refresh_original_reason(
        &self,
        media: MediaId,
        reason: &str,
    ) -> Result<bool, DbError> {
        let done = sqlx::query::<DB>(
            "UPDATE romeka_media_derivative SET reason = ?
             WHERE media_id = ? AND kind = 'access_copy' AND state = 'none'
               AND tool IS NULL AND (reason IS NULL OR reason <> ?)",
        )
        .bind(reason.to_string())
        .bind(super::bind_id(media))
        .bind(reason.to_string())
        .execute(self.pool)
        .await?;
        Ok(DB::rows_affected(&done) > 0)
    }

    /// Every row of one media, in kind order.
    pub async fn for_media(&self, media: MediaId) -> Result<Vec<DerivativeRow>, DbError> {
        self.for_media_ids(std::slice::from_ref(&media)).await
    }

    /// Every row of a page of media, in media and kind order.
    pub async fn for_media_ids(&self, media: &[MediaId]) -> Result<Vec<DerivativeRow>, DbError> {
        if media.is_empty() {
            return Ok(Vec::new());
        }
        let mut statement = super::Statement::<DB>::new("SELECT * FROM romeka_media_derivative");
        statement.push(" WHERE media_id IN (");
        for (index, id) in media.iter().enumerate() {
            if index > 0 {
                statement.push(", ");
            }
            statement.bind(super::bind_id(*id))?;
        }
        statement.push(") ORDER BY media_id, kind");
        let (sql, arguments) = statement.into_parts();
        let rows: Vec<DB::Row> = super::fetch_rows(sql, arguments, self.pool).await?;
        rows.iter().map(DerivativeRow::from_db_row::<DB>).collect()
    }

    /// The oldest queued row this worker can do, claimed for one worker. `None` when nothing is
    /// queued.
    ///
    /// A preview kind is always its own. An `access_copy` row is claimed only when its tool is one
    /// of `commands`, the commands this install has (`Tools::derivative_commands`): `ffmpeg` for an
    /// audio or video copy, `soffice` for an office document's PDF, and the still-master commands
    /// for a JPEG master. Two workers on one queue therefore claim disjoint sets, and neither
    /// settles a row it cannot make.
    ///
    /// The claim is the `UPDATE ... WHERE state = 'pending'`; a candidate another worker took first
    /// leaves zero rows affected, and the next candidate is tried.
    pub async fn claim_next(&self, commands: &[&str]) -> Result<Option<DerivativeRow>, DbError> {
        if commands.is_empty() {
            return Ok(None);
        }
        let mut statement =
            super::Statement::<DB>::new("SELECT * FROM romeka_media_derivative WHERE ");
        push_claimable(&mut statement, commands)?;
        statement.push(" ORDER BY queued, media_id, kind LIMIT 8");
        let (sql, arguments) = statement.into_parts();
        let rows: Vec<DB::Row> = super::fetch_rows(sql, arguments, self.pool).await?;
        for row in &rows {
            let candidate = DerivativeRow::from_db_row::<DB>(row)?;
            if let Some(claimed) = self.claim(&candidate).await? {
                return Ok(Some(claimed));
            }
        }
        Ok(None)
    }

    /// Claim one queued row of one kind. `None` when another worker took it first.
    async fn claim(&self, candidate: &DerivativeRow) -> Result<Option<DerivativeRow>, DbError> {
        let claimed = sqlx::query::<DB>(
            "UPDATE romeka_media_derivative
             SET state = 'running', started = ?, progress = 0, attempts = attempts + 1
             WHERE media_id = ? AND kind = ? AND state = 'pending'",
        )
        .bind(time::now())
        .bind(super::bind_id(candidate.media_id))
        .bind(candidate.kind.name())
        .execute(self.pool)
        .await?;
        if DB::rows_affected(&claimed) == 0 {
            return Ok(None);
        }
        self.get(candidate.media_id, candidate.kind).await
    }

    /// One row, or `None` when it does not exist.
    pub async fn get(
        &self,
        media: MediaId,
        kind: DerivativeKind,
    ) -> Result<Option<DerivativeRow>, DbError> {
        let row = sqlx::query::<DB>(
            "SELECT * FROM romeka_media_derivative WHERE media_id = ? AND kind = ?",
        )
        .bind(super::bind_id(media))
        .bind(kind.name())
        .fetch_optional(self.pool)
        .await?;
        row.as_ref()
            .map(DerivativeRow::from_db_row::<DB>)
            .transpose()
    }

    /// Record how far a long derivative has come. `false` when the row is no longer running.
    pub async fn set_progress(
        &self,
        media: MediaId,
        kind: DerivativeKind,
        progress: u8,
    ) -> Result<bool, DbError> {
        let done = sqlx::query::<DB>(
            "UPDATE romeka_media_derivative SET progress = ?
             WHERE media_id = ? AND kind = ? AND state = 'running'",
        )
        .bind(i64::from(progress.min(100)))
        .bind(super::bind_id(media))
        .bind(kind.name())
        .execute(self.pool)
        .await?;
        Ok(DB::rows_affected(&done) > 0)
    }

    /// Settle a running row. `ready` marks progress complete; every other state keeps the last
    /// progress and records `reason` and `tool`. `false` when the row was not running.
    pub async fn finish(
        &self,
        media: MediaId,
        kind: DerivativeKind,
        state: DerivativeState,
        reason: Option<String>,
        tool: Option<String>,
    ) -> Result<bool, DbError> {
        let mut conn = self.pool.acquire().await?;
        settle::<DB>(&mut conn, media, kind, state, reason, tool).await
    }

    /// [`Self::finish`] as `ready` for a row whose work stored the media's thumbnails, and say so on
    /// the media in the same transaction. A reader that goes by the media and one that goes by this
    /// row then start to show the pictures together, and a power cut cannot leave a `ready` row
    /// beside a media that says it has no picture. The media is marked too when the row was not
    /// running, because its files are stored.
    pub async fn finish_with_thumbnails(
        &self,
        media: MediaId,
        kind: DerivativeKind,
        tool: Option<String>,
    ) -> Result<bool, DbError> {
        let mut tx = self.pool.begin_with(DB::begin_write()).await?;
        // The media first, as its delete locks it before the rows that cascade.
        super::media::mark_thumbnails::<DB>(&mut tx, media).await?;
        let done = settle::<DB>(&mut tx, media, kind, DerivativeState::Ready, None, tool).await?;
        tx.commit().await?;
        Ok(done)
    }

    /// How many rows a worker with `commands` can claim: every preview row, and an `access_copy`
    /// row whose tool is one of them. A row waiting for a command this install does not have is not
    /// counted, because starting the worker for it would only have it leave the row alone.
    pub async fn pending(&self, commands: &[&str]) -> Result<u64, DbError> {
        if commands.is_empty() {
            return Ok(0);
        }
        let mut statement =
            super::Statement::<DB>::new("SELECT count(*) FROM romeka_media_derivative WHERE ");
        push_claimable(&mut statement, commands)?;
        let (sql, arguments) = statement.into_parts();
        let count: i64 = sqlx::query_scalar_with::<DB, i64, _>(sql, arguments)
            .fetch_one(self.pool)
            .await?;
        Ok(count.max(0) as u64)
    }

    /// End the worker's `job` row as `completed`, unless a row it can claim is waiting. `false`
    /// when one is, and when the job is not `in_progress` (asked to stop, ended or deleted).
    ///
    /// One statement, because a create queues its row first and only then looks for an active
    /// worker. With the last look at the queue and the end of the job apart, a row queued between
    /// them saw a worker that would never claim it. `commands` must be the ones the worker claims
    /// with, or a row it leaves alone would hold it here for good.
    pub async fn end_worker(&self, job: JobId, commands: &[&str]) -> Result<bool, DbError> {
        let mut statement =
            super::Statement::<DB>::new("UPDATE job SET status = 'completed', ended = ");
        statement.bind(time::format(time::now()))?;
        statement.push(" WHERE id = ");
        statement.bind(super::bind_id(job))?;
        statement.push(" AND status = 'in_progress'");
        // A worker with no command claims nothing (`claim_next`), so no row can hold it.
        if !commands.is_empty() {
            statement.push(" AND NOT EXISTS (SELECT 1 FROM romeka_media_derivative WHERE ");
            push_claimable(&mut statement, commands)?;
            statement.push(")");
        }
        let (sql, arguments) = statement.into_parts();
        let done = sqlx::query_with::<DB, _>(sql, arguments)
            .execute(self.pool)
            .await?;
        Ok(DB::rows_affected(&done) > 0)
    }

    /// Whether a worker with `commands` could have something to do: a row it can claim, a copy
    /// [`Self::queue_for_tools`] would queue, or a `running` row, which can be one a dead worker
    /// left. One read, for a caller that asks often.
    pub async fn work_waits(&self, commands: &[&str], attempts: u32) -> Result<bool, DbError> {
        if commands.is_empty() {
            return Ok(false);
        }
        // The list of states is what lets the index leave out the ready rows.
        let mut statement = super::Statement::<DB>::new(
            "SELECT 1 FROM romeka_media_derivative
             WHERE state IN ('running', 'pending', 'none')
               AND (state = 'running' OR (",
        );
        push_claimable(&mut statement, commands)?;
        statement.push(") OR (");
        push_lacked(&mut statement, commands, attempts)?;
        statement.push(")) LIMIT 1");
        let (sql, arguments) = statement.into_parts();
        let found: Option<i64> = sqlx::query_scalar_with::<DB, i64, _>(sql, arguments)
            .fetch_optional(self.pool)
            .await?;
        Ok(found.is_some())
    }

    /// Queue each access copy that another install settled because it lacked one of `commands`.
    /// Never a failed row. A row that has had `attempts` runs is left too: it came back to `none`
    /// from a worker, and would do so each time. Answers how many it queued.
    pub async fn queue_for_tools(&self, commands: &[&str], attempts: u32) -> Result<u64, DbError> {
        if commands.is_empty() {
            return Ok(0);
        }
        let mut statement = super::Statement::<DB>::new(
            "UPDATE romeka_media_derivative
             SET state = 'pending', reason = NULL, progress = NULL, started = NULL,
                 finished = NULL, queued = ",
        );
        statement.bind(time::now())?;
        statement.push(" WHERE ");
        push_lacked(&mut statement, commands, attempts)?;
        let (sql, arguments) = statement.into_parts();
        let done = sqlx::query_with::<DB, _>(sql, arguments)
            .execute(self.pool)
            .await?;
        Ok(DB::rows_affected(&done))
    }

    /// Take back what dead workers left: put every `running` row in the queue again. A row that
    /// has had `attempts` runs settles `failed` with `reason` instead, so an original that ends its
    /// worker each time stops doing it. Answers how many rows it changed.
    ///
    /// Only for a caller that knows no worker is alive ([`crate::DbPool::try_worker_lock`]).
    pub async fn take_back(&self, attempts: u32, reason: &str) -> Result<u64, DbError> {
        // Each create comes here, and an update of nothing takes SQLite's write lock too.
        let running: Option<i64> = sqlx::query_scalar::<DB, i64>(
            "SELECT 1 FROM romeka_media_derivative WHERE state = 'running' LIMIT 1",
        )
        .fetch_optional(self.pool)
        .await?;
        if running.is_none() {
            return Ok(0);
        }
        let failed = sqlx::query::<DB>(
            "UPDATE romeka_media_derivative SET state = 'failed', reason = ?, finished = ?
             WHERE state = 'running' AND attempts >= ?",
        )
        .bind(reason.to_string())
        .bind(time::now())
        .bind(i64::from(attempts))
        .execute(self.pool)
        .await?;
        let queued = sqlx::query::<DB>(
            "UPDATE romeka_media_derivative
             SET state = 'pending', progress = NULL, started = NULL
             WHERE state = 'running'",
        )
        .execute(self.pool)
        .await?;
        Ok(DB::rows_affected(&failed) + DB::rows_affected(&queued))
    }

    /// Put a running row back in the queue, as a worker that stopped a long
    /// derivative does: nothing it wrote is kept and the next worker starts
    /// again. `false` when the row was not running.
    pub async fn requeue(&self, media: MediaId, kind: DerivativeKind) -> Result<bool, DbError> {
        let done = sqlx::query::<DB>(
            "UPDATE romeka_media_derivative
             SET state = 'pending', progress = NULL, started = NULL
             WHERE media_id = ? AND kind = ? AND state = 'running'",
        )
        .bind(super::bind_id(media))
        .bind(kind.name())
        .execute(self.pool)
        .await?;
        Ok(DB::rows_affected(&done) > 0)
    }
}

/// The `WHERE` a derivative worker claims by: every preview row, and an
/// `access_copy` row whose command is one of `commands`.
fn push_claimable<DB: Backend>(
    statement: &mut super::Statement<DB>,
    commands: &[&str],
) -> Result<(), DbError>
where
    for<'x> String: Encode<'x, DB> + Type<DB>,
{
    statement.push("state = 'pending' AND (kind <> 'access_copy' OR tool IN (");
    push_commands(statement, commands)?;
    statement.push("))");
    Ok(())
}

/// The access copies settled `none` for want of one of `commands`, in fewer than `attempts` runs.
fn push_lacked<DB: Backend>(
    statement: &mut super::Statement<DB>,
    commands: &[&str],
    attempts: u32,
) -> Result<(), DbError>
where
    for<'x> String: Encode<'x, DB> + Type<DB>,
    for<'x> i64: Encode<'x, DB> + Type<DB>,
{
    statement.push("state = 'none' AND kind = 'access_copy' AND attempts < ");
    statement.bind(i64::from(attempts))?;
    statement.push(" AND tool IN (");
    push_commands(statement, commands)?;
    statement.push(")");
    Ok(())
}

fn push_commands<DB: Backend>(
    statement: &mut super::Statement<DB>,
    commands: &[&str],
) -> Result<(), DbError>
where
    for<'x> String: Encode<'x, DB> + Type<DB>,
{
    for (index, command) in commands.iter().enumerate() {
        if index > 0 {
            statement.push(", ");
        }
        statement.bind((*command).to_string())?;
    }
    Ok(())
}
