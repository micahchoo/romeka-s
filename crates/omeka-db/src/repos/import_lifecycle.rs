//! When an import's job is alive, and the two starts that depend on it.
//!
//! A job process that dies (killed, container restart) cannot write its ending, so `running` or
//! `undoing` alone does not prove that a worker is there. The worker proves it with a heartbeat:
//! the time it last wrote, kept in the summary JSON as [`HEARTBEAT`]. An import that claims to run
//! is dead when its job row has ended, or when its newest evidence of life (the heartbeat, else its
//! job's start) is older than [`DEAD_AFTER`]. The first reader that finds it dead records that
//! ([`ImportRepo::settle_dead`]): job `error`, import `run_failed` or `undo_failed` with
//! `finished` and the summary's [`DIED`]. After that, every reader sees stored states only.
//!
//! [`ImportRepo::start_run`] and [`ImportRepo::start_undo`] are one serialized transaction each
//! ([`Backend::begin_write`], [`Backend::for_update`]): settle the dead, check this import's state,
//! refuse while another import runs or undoes, then move it. Two concurrent starts cannot both win.
//! A run start names the plan revision the caller checked, and a changed revision refuses it. It
//! freezes the plan into `ran_plan`; a retry of a failed run, or of a `done` import that lists
//! failures, keeps the frozen one.

use std::time::Duration;

use chrono::{NaiveDateTime, TimeDelta};
use serde_json::{Map, Value};
use sqlx::{ColumnIndex, Decode, Encode, Executor, IntoArguments, Transaction, Type};

use super::{ImportRepo, bind_id, json_text};
use crate::DbError;
use crate::backend::Backend;
use crate::ids::{ImportId, JobId};
use crate::rows::{ImportStatus, may_run};
use crate::time;

/// How long a running or undoing import may go without a heartbeat before it counts as dead.
pub const DEAD_AFTER: TimeDelta = TimeDelta::minutes(2);

/// How often a working job writes its heartbeat: well inside [`DEAD_AFTER`].
pub const HEARTBEAT_EVERY: Duration = Duration::from_secs(10);

/// The summary member that holds the worker's last heartbeat, in the stored datetime format.
pub const HEARTBEAT: &str = "heartbeat";

/// The summary member that records when a reader found the import's worker dead.
pub const DIED: &str = "died";

/// The summary member that records when the worker ended its run on a TERM, after the record in
/// hand: the process was asked to go, so the run did not end on its own.
pub const INTERRUPTED: &str = "interrupted";

/// The summary member that counts how often the server resumed the run by itself.
pub const RESUMED: &str = "resumed";

/// The job statuses of a worker that may still write: upstream's `STATUS_STARTING`,
/// `STATUS_IN_PROGRESS` and `STATUS_STOPPING`.
const LIVE_JOB: [&str; 3] = ["starting", "in_progress", "stopping"];

/// What a start did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartOutcome {
    /// The import moved to `running` or `undoing`.
    Started,
    /// No import has this id.
    Missing,
    /// This import's state does not allow the start; nothing changed.
    Refused(ImportStatus),
    /// Another import is running or undoing with a live worker; nothing changed.
    Busy(ImportId),
    /// A run start named another plan revision than the stored one; nothing changed.
    Changed { revision: u64 },
    /// An undo start for an import whose ledger records a delete, which is not undone.
    Deleted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Start {
    /// The revision the caller checked.
    Run(u64),
    /// A run the server goes on with by itself, at the revision it checked.
    Resume(u64),
    Undo,
}

impl Start {
    fn allows(self, status: ImportStatus, summary: Option<&Value>, stop_requested: bool) -> bool {
        match self {
            Self::Run(_) => may_run(status, summary),
            Self::Resume(_) => {
                status == ImportStatus::RunFailed && resumable(summary, stop_requested)
            }
            Self::Undo => matches!(
                status,
                ImportStatus::Done
                    | ImportStatus::RunFailed
                    | ImportStatus::UndoFailed
                    | ImportStatus::PartlyUndone
            ),
        }
    }

    /// The move. A draft has no `ran_plan`, so `COALESCE` freezes its plan, and a retry keeps the
    /// plan its first run froze. The import names no job until the caller links the new one, so a
    /// reader sees a start and not the job of the last run.
    fn update(self) -> &'static str {
        match self {
            Self::Run(_) | Self::Resume(_) => {
                "UPDATE romeka_import
                 SET status = 'running', job_id = NULL, ran_plan = COALESCE(ran_plan, plan),
                     finished = NULL, stop_requested = 0, summary = ?
                 WHERE id = ?"
            }
            Self::Undo => {
                "UPDATE romeka_import
                 SET status = 'undoing', job_id = NULL, finished = NULL, stop_requested = 0,
                     summary = ?
                 WHERE id = ?"
            }
        }
    }
}

/// Whether the worker of a running or undoing import is gone. `job` is its job row's status
/// (`None` with no job row yet), `pulse` its newest evidence of life.
fn is_dead(job: Option<&str>, pulse: Option<NaiveDateTime>, now: NaiveDateTime) -> bool {
    job.is_some_and(|status| !LIVE_JOB.contains(&status))
        || pulse.is_none_or(|beat| now - beat > DEAD_AFTER)
}

/// Whether a failed run's worker went without the person asking: a reader found it dead, or a
/// TERM interrupted it. A run the person stopped, or asked to stop, never resumes.
fn resumable(summary: Option<&Value>, stop_requested: bool) -> bool {
    let Some(summary) = summary else {
        return false;
    };
    let stopped = summary.get("stopped").and_then(Value::as_bool) == Some(true);
    !stop_requested
        && !stopped
        && (summary.get(DIED).is_some() || summary.get(INTERRUPTED).is_some())
}

/// Now, in the stored datetime format a summary member such as [`INTERRUPTED`] holds.
#[must_use]
pub fn stamp_now() -> String {
    time::format(time::now())
}

/// How often the server has resumed the run of `summary` by itself.
#[must_use]
pub fn resumed_of(summary: Option<&Value>) -> u64 {
    summary
        .and_then(|summary| summary.get(RESUMED))
        .and_then(Value::as_u64)
        .unwrap_or(0)
}

fn heartbeat_of(summary: Option<&Value>) -> Option<NaiveDateTime> {
    summary?
        .get(HEARTBEAT)?
        .as_str()
        .and_then(|stored| time::parse(stored).ok())
}

impl crate::rows::ImportRow {
    /// Whether the summary's [`HEARTBEAT`] is younger than [`DEAD_AFTER`]: a worker proved it
    /// was alive that recently. `romeka job run` refuses a second worker then.
    pub fn heartbeat_is_live(&self) -> bool {
        heartbeat_of(self.summary.as_ref()).is_some_and(|beat| time::now() - beat < DEAD_AFTER)
    }
}

/// `summary` as an object with `key` set to `value`. A missing or non-object summary starts empty.
pub(crate) fn with_member(summary: Option<Value>, key: &str, value: Value) -> Value {
    let mut members = match summary {
        Some(Value::Object(members)) => members,
        _ => Map::new(),
    };
    members.insert(key.to_string(), value);
    Value::Object(members)
}

/// An import that claims to run or undo, with what its worker left behind.
struct Claim {
    id: ImportId,
    status: ImportStatus,
    job: Option<JobId>,
    job_status: Option<String>,
    job_started: Option<NaiveDateTime>,
    pulse: Option<NaiveDateTime>,
    summary: Option<Value>,
}

impl Claim {
    fn is_dead(&self, now: NaiveDateTime) -> bool {
        is_dead(self.job_status.as_deref(), self.pulse, now)
    }

    /// The state a dead claim is recorded in.
    fn failed(&self) -> ImportStatus {
        if self.status == ImportStatus::Undoing {
            ImportStatus::UndoFailed
        } else {
            ImportStatus::RunFailed
        }
    }
}

impl<DB: Backend> ImportRepo<'_, DB>
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: IntoArguments<DB>,
    usize: ColumnIndex<DB::Row>,
    for<'x> i64: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> Option<i64>: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> String: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> Option<String>: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> &'x str: Encode<'x, DB> + Type<DB> + ColumnIndex<DB::Row>,
{
    /// Move a draft, a failed run, or a `done` import whose summary lists failures to `running`,
    /// if `revision` is the plan revision the caller checked ([`StartOutcome::Changed`]
    /// otherwise). Refused for any other state, or while another import is live.
    pub async fn start_run(&self, id: ImportId, revision: u64) -> Result<StartOutcome, DbError> {
        self.start(id, Start::Run(revision)).await
    }

    /// Move a failed run whose worker went without the person asking (its summary records
    /// [`DIED`] or [`INTERRUPTED`], and no stop was asked for) back to `running`, and count the
    /// resume in [`RESUMED`]. Refused like [`Self::start_run`] otherwise, so two servers that
    /// both resume at boot start it once.
    pub async fn start_resume(&self, id: ImportId, revision: u64) -> Result<StartOutcome, DbError> {
        self.start(id, Start::Resume(revision)).await
    }

    /// The failed runs [`Self::start_resume`] would move, oldest first. It reads only stored
    /// states, so call [`Self::settle_dead`] first.
    pub async fn resumable(&self) -> Result<Vec<ImportId>, DbError> {
        let rows = sqlx::query(
            "SELECT id, summary, stop_requested FROM romeka_import
             WHERE status = 'run_failed' ORDER BY id",
        )
        .fetch_all(self.pool)
        .await?;
        let mut found = Vec::new();
        for row in &rows {
            let summary = DB::opt_json(row, "summary")?;
            if resumable(summary.as_ref(), DB::boolean(row, "stop_requested")?) {
                found.push(DB::id(row, "id")?);
            }
        }
        Ok(found)
    }

    /// Each running import with the job that runs it, alive or not yet proven dead.
    pub async fn running(&self) -> Result<Vec<(ImportId, Option<JobId>)>, DbError> {
        Ok(claims(self.pool, "")
            .await?
            .into_iter()
            .filter(|claim| claim.status == ImportStatus::Running)
            .map(|claim| (claim.id, claim.job))
            .collect())
    }

    /// When the job of the import that runs now started; `None` when no live worker runs one. It
    /// stores the files of a record before it commits the record's rows, and a record can hold
    /// many files, so a file stored since then may be one whose row is still to come.
    pub async fn storing_since(&self) -> Result<Option<NaiveDateTime>, DbError> {
        let now = time::now();
        Ok(claims(self.pool, "")
            .await?
            .into_iter()
            .filter(|claim| claim.status == ImportStatus::Running && !claim.is_dead(now))
            .filter_map(|claim| claim.job_started)
            .min())
    }

    /// Move an import that is `done`, `run_failed`, `undo_failed` or `partly_undone` to
    /// `undoing`. Refused otherwise, for an import whose ledger records a delete (a delete is not
    /// undone), or while another import is live.
    pub async fn start_undo(&self, id: ImportId) -> Result<StartOutcome, DbError> {
        self.start(id, Start::Undo).await
    }

    /// Record every dead running import as `run_failed`, every dead undoing one as
    /// `undo_failed`, and its job as ended `error`. The ids it settled; repeating it finds
    /// nothing more to do.
    pub async fn settle_dead(&self) -> Result<Vec<ImportId>, DbError> {
        let now = time::now();
        let claims = claims(self.pool, "").await?;
        if !claims.iter().any(|claim| claim.is_dead(now)) {
            return Ok(Vec::new());
        }
        let mut tx = self.pool.begin_with(DB::begin_write()).await?;
        lock_imports(&mut tx).await?;
        let settled = settle(&mut tx, now).await?;
        tx.commit().await?;
        Ok(settled)
    }

    /// Write the heartbeat of `job`, the worker of `id`. False when the import no longer runs or
    /// undoes under this job, for example because a reader found it dead and a new undo started:
    /// the worker should then stop.
    pub async fn heartbeat(&self, id: ImportId, job: JobId) -> Result<bool, DbError> {
        let done = sqlx::query(
            "UPDATE romeka_import SET summary = json_set(COALESCE(summary, '{}'), '$.heartbeat', ?)
             WHERE id = ? AND job_id = ? AND status IN ('running', 'undoing')",
        )
        .bind(time::format(time::now()))
        .bind(bind_id(id))
        .bind(bind_id(job))
        .execute(self.pool)
        .await?;
        Ok(DB::rows_affected(&done) > 0)
    }

    /// Whether `job` runs `id`, and keep it so until `tx` ends: a start, and a reader that finds
    /// the worker dead, wait for `tx`. Call it before the first read of `tx`.
    pub async fn hold(
        tx: &mut Transaction<'static, DB>,
        id: ImportId,
        job: JobId,
    ) -> Result<bool, DbError> {
        let sql = format!(
            "SELECT id FROM romeka_import WHERE id = ? AND job_id = ? AND status = 'running'{}",
            DB::for_update()
        );
        let held = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(bind_id(id))
            .bind(bind_id(job))
            .fetch_optional(&mut **tx)
            .await?;
        Ok(held.is_some())
    }

    async fn start(&self, id: ImportId, start: Start) -> Result<StartOutcome, DbError> {
        let now = time::now();
        let mut tx = self.pool.begin_with(DB::begin_write()).await?;
        lock_imports(&mut tx).await?;
        settle(&mut tx, now).await?;
        let outcome = decide(&mut tx, id, start, now).await?;
        tx.commit().await?;
        Ok(outcome)
    }
}

/// Lock every import row, so concurrent starts take turns. SQLite already holds its write lock.
async fn lock_imports<DB: Backend>(tx: &mut Transaction<'static, DB>) -> Result<(), DbError>
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: IntoArguments<DB>,
{
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT id FROM romeka_import{}",
        DB::for_update()
    )))
    .fetch_all(&mut **tx)
    .await?;
    Ok(())
}

async fn claims<'e, DB, E>(executor: E, lock: &str) -> Result<Vec<Claim>, DbError>
where
    DB: Backend,
    E: Executor<'e, Database = DB>,
    DB::Arguments: IntoArguments<DB>,
{
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT i.id, i.status, i.job_id, i.summary, j.status AS job_status,
                j.started AS job_started
         FROM romeka_import i LEFT JOIN job j ON j.id = i.job_id
         WHERE i.status IN ('running', 'undoing'){lock}"
    )))
    .fetch_all(executor)
    .await?;
    rows.iter()
        .map(|row| {
            let summary = DB::opt_json(row, "summary")?;
            let job_started = DB::opt_datetime(row, "job_started")?;
            let pulse = heartbeat_of(summary.as_ref()).or(job_started);
            Ok(Claim {
                id: DB::id(row, "id")?,
                status: ImportStatus::parse(&DB::text(row, "status")?)?,
                job: DB::opt_id(row, "job_id")?,
                job_status: DB::opt_text(row, "job_status")?,
                job_started,
                pulse,
                summary,
            })
        })
        .collect()
}

async fn settle<DB: Backend>(
    tx: &mut Transaction<'static, DB>,
    now: NaiveDateTime,
) -> Result<Vec<ImportId>, DbError>
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: IntoArguments<DB>,
    for<'x> i64: Encode<'x, DB> + Type<DB>,
    for<'x> String: Encode<'x, DB> + Type<DB>,
    for<'x> &'x str: Encode<'x, DB> + Type<DB>,
{
    let stamp = time::format(now);
    let mut settled = Vec::new();
    for claim in claims(&mut **tx, DB::for_update()).await? {
        if !claim.is_dead(now) {
            continue;
        }
        let failed = claim.failed();
        let summary = with_member(claim.summary, DIED, Value::String(stamp.clone()));
        sqlx::query("UPDATE romeka_import SET status = ?, finished = ?, summary = ? WHERE id = ?")
            .bind(failed.as_str())
            .bind(stamp.clone())
            .bind(json_text(&summary)?)
            .bind(bind_id(claim.id))
            .execute(&mut **tx)
            .await?;
        if let Some(job) = claim.job
            && claim
                .job_status
                .as_deref()
                .is_some_and(|status| LIVE_JOB.contains(&status))
        {
            let since = claim
                .pulse
                .map_or_else(|| "its start".to_string(), time::format);
            sqlx::query("UPDATE job SET status = 'error', ended = ? WHERE id = ?")
                .bind(stamp.clone())
                .bind(bind_id(job))
                .execute(&mut **tx)
                .await?;
            sqlx::query(DB::append_job_log())
                .bind(format!(
                    "The job process stopped: no heartbeat since {since}. The import is {}.",
                    failed.as_str()
                ))
                .bind(bind_id(job))
                .execute(&mut **tx)
                .await?;
        }
        settled.push(claim.id);
    }
    Ok(settled)
}

async fn decide<DB: Backend>(
    tx: &mut Transaction<'static, DB>,
    id: ImportId,
    start: Start,
    now: NaiveDateTime,
) -> Result<StartOutcome, DbError>
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: IntoArguments<DB>,
    for<'x> i64: Encode<'x, DB> + Type<DB>,
    for<'x> String: Encode<'x, DB> + Type<DB>,
{
    let lock = DB::for_update();
    let Some(row) = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT status, revision, summary, stop_requested FROM romeka_import WHERE id = ?{lock}"
    )))
    .bind(bind_id(id))
    .fetch_optional(&mut **tx)
    .await?
    else {
        return Ok(StartOutcome::Missing);
    };
    let status = ImportStatus::parse(&DB::text(&row, "status")?)?;
    let mut summary = DB::opt_json(&row, "summary")?;
    if !start.allows(
        status,
        summary.as_ref(),
        DB::boolean(&row, "stop_requested")?,
    ) {
        return Ok(StartOutcome::Refused(status));
    }
    if start == Start::Undo && deleted_any(tx, id).await? {
        return Ok(StartOutcome::Deleted);
    }
    if let Start::Run(checked) | Start::Resume(checked) = start {
        let stored: u64 = DB::id(&row, "revision")?;
        if stored != checked {
            return Ok(StartOutcome::Changed { revision: stored });
        }
    }
    let busy = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT id FROM romeka_import WHERE status IN ('running', 'undoing') AND id <> ?{lock}"
    )))
    .bind(bind_id(id))
    .fetch_optional(&mut **tx)
    .await?;
    if let Some(busy) = busy {
        return Ok(StartOutcome::Busy(DB::id(&busy, "id")?));
    }
    let resumed = resumed_of(summary.as_ref());
    if let Some(Value::Object(members)) = &mut summary {
        members.remove(DIED);
        members.remove(INTERRUPTED);
        if let Start::Resume(_) = start {
            members.insert(RESUMED.to_string(), Value::from(resumed + 1));
        }
    }
    let summary = with_member(summary, HEARTBEAT, Value::String(time::format(now)));
    sqlx::query(start.update())
        .bind(json_text(&summary)?)
        .bind(bind_id(id))
        .execute(&mut **tx)
        .await?;
    Ok(StartOutcome::Started)
}

/// Whether the import's ledger records a resource it deleted.
async fn deleted_any<DB: Backend>(
    tx: &mut Transaction<'static, DB>,
    id: ImportId,
) -> Result<bool, DbError>
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: IntoArguments<DB>,
    for<'x> i64: Encode<'x, DB> + Type<DB>,
{
    let found = sqlx::query(
        "SELECT 1 FROM romeka_import_resource WHERE import_id = ? AND change_kind = 'deleted'
         LIMIT 1",
    )
    .bind(bind_id(id))
    .fetch_optional(&mut **tx)
    .await?;
    Ok(found.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(stored: &str) -> NaiveDateTime {
        time::parse(stored).unwrap_or_default()
    }

    #[test]
    fn a_worker_is_dead_once_its_job_ends_or_its_pulse_is_two_minutes_old() {
        let now = at("2026-10-19 12:00:00");
        let fresh = Some(at("2026-10-19 11:58:00"));
        let stale = Some(at("2026-10-19 11:57:59"));
        for live in LIVE_JOB {
            assert!(
                !is_dead(Some(live), fresh, now),
                "{live} with a fresh pulse"
            );
            assert!(is_dead(Some(live), stale, now), "{live} with a stale pulse");
        }
        assert!(!is_dead(None, fresh, now), "no job row yet, fresh pulse");
        for ended in ["error", "stopped", "completed"] {
            assert!(is_dead(Some(ended), fresh, now), "{ended}");
        }
        assert!(
            is_dead(Some("in_progress"), None, now),
            "no evidence of life"
        );
    }

    #[test]
    fn a_run_resumes_only_when_its_worker_went_without_the_person_asking() {
        let died = serde_json::json!({ "stopped": false, "died": "2026-10-22 12:00:00" });
        let interrupted = serde_json::json!({ "interrupted": "2026-10-22 12:00:00" });
        let stopped = serde_json::json!({ "stopped": true, "died": "2026-10-22 12:00:00" });
        let failed = serde_json::json!({ "stopped": false });
        assert!(resumable(Some(&died), false));
        assert!(resumable(Some(&interrupted), false));
        assert!(!resumable(Some(&died), true), "a stop was asked for");
        assert!(!resumable(Some(&stopped), false));
        assert!(!resumable(Some(&failed), false), "the worker ended it");
        assert!(!resumable(None, false));
    }

    #[test]
    fn the_heartbeat_is_read_from_the_summary_in_the_stored_format() {
        let summary = serde_json::json!({ "heartbeat": "2026-10-19 12:00:00", "items": 1 });
        assert_eq!(
            heartbeat_of(Some(&summary)),
            Some(at("2026-10-19 12:00:00"))
        );
        assert_eq!(
            heartbeat_of(Some(&serde_json::json!({ "heartbeat": 5 }))),
            None
        );
        assert_eq!(heartbeat_of(None), None);
    }
}
