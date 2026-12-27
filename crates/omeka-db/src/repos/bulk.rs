//! `romeka_bulk` and `romeka_bulk_target`: a bulk run's life and the reads around it.
//!
//! A run is written whole at preview, its selection frozen into one target row per item. A start
//! moves the state with one guarded statement, so two starts cannot both win. The job proves it
//! is alive with [`BulkRepo::pulse`], which also hands it the state a stop request left; a run
//! whose heartbeat is older than [`DEAD_AFTER`] is settled by [`BulkRepo::settle_dead`]. The
//! per-item transactions live in `bulk_writes`, the reads over the selected items in
//! `bulk_reads`.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{NaiveDateTime, TimeDelta};
use sqlx::{Arguments, ColumnIndex, Decode, Encode, Executor, IntoArguments, Pool, Sqlite, Type};

use super::{DEAD_AFTER, Presence, Statement, bind_id, insert_id, json_text, new_id};
use crate::DbError;
use crate::backend::Backend;
use crate::ids::{BulkId, ItemId, JobId, UserId};
use crate::rows::{
    BeforeImage, BulkEnding, BulkKind, BulkPhase, BulkRow, BulkStatus, BulkTargetRow, Described,
    ItemMembers, NewBulk, TargetCounts, TargetState,
};
use crate::time;
use crate::yielding::execute_or_skip;

/// Rows per insert or `IN (...)` list.
const CHUNK: usize = 500;

/// How long a preview stays good: past it, the selection and the counts it showed are stale, the
/// run may not start, and [`BulkRepo::settle_dead`] deletes it with its targets.
pub const PREVIEW_LASTS: TimeDelta = TimeDelta::minutes(10);

/// A target an undo would deal with, and what its item looks like now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoCandidate {
    pub item: ItemId,
    pub state: TargetState,
    pub written: Option<NaiveDateTime>,
    pub now: Presence,
    /// The image the run kept.
    pub image: BeforeImage,
    /// The item's sets and sites now; empty when it is gone.
    pub members: ItemMembers,
}

/// An item's describing fields, with its title for a preview line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DescribedItem {
    pub item: ItemId,
    pub title: Option<String>,
    pub fields: Described,
}

/// Whose runs [`BulkRepo::recent`] lists. "Everyone" is its own case, so a caller without a user
/// id cannot fall through to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunsOf {
    Everyone,
    Owner(UserId),
}

/// `romeka_bulk` rows and their targets.
pub struct BulkRepo<'a, DB: Backend = Sqlite> {
    pub(super) pool: &'a Pool<DB>,
}

impl<'a, DB: Backend> BulkRepo<'a, DB>
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: IntoArguments<DB>,
    usize: ColumnIndex<DB::Row>,
    for<'x> i64: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> Option<i64>: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> bool: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> String: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> Option<String>: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> Vec<u8>: Decode<'x, DB> + Type<DB>,
    for<'x> Option<Vec<u8>>: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> &'x str: Encode<'x, DB> + Type<DB> + ColumnIndex<DB::Row>,
    for<'x> f64: Decode<'x, DB> + Type<DB>,
{
    pub fn new(pool: &'a Pool<DB>) -> Self {
        Self { pool }
    }

    /// Write a previewed run and one pending target per item, in one transaction.
    pub async fn create(&self, new: &NewBulk) -> Result<BulkRow, DbError> {
        let created = time::now();
        let total = new.items.len() as u64;
        let mut tx = self.pool.begin().await?;
        let query = sqlx::query(
            "INSERT INTO romeka_bulk (owner_id, kind, query, change_json, status, total, created)
             VALUES (?, ?, ?, ?, 'previewed', ?, ?)",
        )
        .bind(super::bind_opt_id(new.owner_id))
        .bind(new.kind.as_str())
        .bind(json_text(&new.query)?)
        .bind(json_text(&new.change)?)
        .bind(total as i64)
        .bind(time::format(created));
        let id = BulkId(insert_id(query, &mut *tx).await?);
        for chunk in new.items.chunks(CHUNK) {
            let mut statement = Statement::<DB>::new(
                "INSERT INTO romeka_bulk_target (bulk_id, item_id, state) VALUES ",
            );
            for (index, item) in chunk.iter().enumerate() {
                if index > 0 {
                    statement.push(", ");
                }
                statement.push("(");
                statement.bind(bind_id(id))?;
                statement.push(", ");
                statement.bind(bind_id(*item))?;
                statement.push(", 'pending')");
            }
            let (sql, arguments) = statement.into_parts();
            sqlx::query_with::<DB, _>(sql, arguments)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(BulkRow {
            id,
            owner_id: new.owner_id,
            kind: new.kind,
            query: new.query.clone(),
            change: new.change.clone(),
            status: BulkStatus::Previewed,
            total,
            done: 0,
            failed: 0,
            job_id: None,
            error: None,
            created,
            started: None,
            ended: None,
            heartbeat: None,
            purged: None,
        })
    }

    pub async fn get(&self, id: BulkId) -> Result<Option<BulkRow>, DbError> {
        let row = sqlx::query("SELECT * FROM romeka_bulk WHERE id = ?")
            .bind(bind_id(id))
            .fetch_optional(self.pool)
            .await?;
        row.as_ref().map(BulkRow::from_db_row::<DB>).transpose()
    }

    /// The newest runs first, of the people `whose` names. A preview older than [`PREVIEW_LASTS`]
    /// is left out, also while [`Self::settle_dead`] could not delete it.
    pub async fn recent(&self, whose: RunsOf, limit: i64) -> Result<Vec<BulkRow>, DbError> {
        let expired = time::format(time::now() - PREVIEW_LASTS);
        let rows = match whose {
            RunsOf::Owner(owner) => {
                sqlx::query(
                    "SELECT * FROM romeka_bulk
                     WHERE owner_id = ? AND NOT (status = 'previewed' AND created < ?)
                     ORDER BY id DESC LIMIT ?",
                )
                .bind(bind_id(owner))
                .bind(expired)
                .bind(limit)
                .fetch_all(self.pool)
                .await?
            }
            RunsOf::Everyone => {
                sqlx::query(
                    "SELECT * FROM romeka_bulk
                     WHERE NOT (status = 'previewed' AND created < ?)
                     ORDER BY id DESC LIMIT ?",
                )
                .bind(expired)
                .bind(limit)
                .fetch_all(self.pool)
                .await?
            }
        };
        rows.iter().map(BulkRow::from_db_row::<DB>).collect()
    }

    /// Move the run into `phase` when its state allows it, with a fresh heartbeat and no job
    /// yet. False when another start won, or the state does not allow it.
    pub async fn start(&self, id: BulkId, phase: BulkPhase) -> Result<bool, DbError> {
        let from = |kind: BulkKind| {
            let from = BulkStatus::ALL.iter().filter(move |status| match phase {
                BulkPhase::Run => status.may_run(),
                BulkPhase::Undo => status.may_undo(kind),
            });
            from.map(|status| status.as_str())
        };
        let now = time::format(time::now());
        let mut statement = Statement::<DB>::new("UPDATE romeka_bulk SET status = ");
        statement.bind(phase.working().as_str())?;
        statement.push(", heartbeat = ");
        statement.bind(now.clone())?;
        statement.push(", started = COALESCE(started, ");
        statement.bind(now)?;
        statement
            .push("), ended = NULL, error = NULL, job_id = NULL WHERE purged IS NULL AND id = ");
        statement.bind(bind_id(id))?;
        for (kind, open) in [
            (BulkKind::Edit, " AND ((kind = 'edit' AND status IN ("),
            (BulkKind::Delete, ") OR (kind = 'delete' AND status IN ("),
        ] {
            push_names(&mut statement, open, from(kind))?;
        }
        statement.push("))");
        let (sql, arguments) = statement.into_parts();
        let done = sqlx::query_with::<DB, _>(sql, arguments)
            .execute(self.pool)
            .await?;
        Ok(DB::rows_affected(&done) > 0)
    }

    pub async fn set_job(&self, id: BulkId, job: JobId) -> Result<(), DbError> {
        sqlx::query("UPDATE romeka_bulk SET job_id = ? WHERE id = ?")
            .bind(bind_id(job))
            .bind(bind_id(id))
            .execute(self.pool)
            .await?;
        Ok(())
    }

    /// Ask the job to stop after its chunk. False when nothing works on the run.
    pub async fn request_stop(&self, id: BulkId) -> Result<bool, DbError> {
        let done = sqlx::query(
            "UPDATE romeka_bulk
             SET status = CASE status WHEN 'running' THEN 'stopping' ELSE 'undo_stopping' END
             WHERE id = ? AND status IN ('running', 'undoing')",
        )
        .bind(bind_id(id))
        .execute(self.pool)
        .await?;
        Ok(DB::rows_affected(&done) > 0)
    }

    /// Write the heartbeat and the counts of `job`, the worker of `id`, and answer the run's
    /// state, a stop request's included. `None` when the run no longer works under this job.
    pub async fn pulse(
        &self,
        id: BulkId,
        job: JobId,
        phase: BulkPhase,
        counts: &TargetCounts,
    ) -> Result<Option<BulkStatus>, DbError> {
        let mut statement = Statement::<DB>::new("UPDATE romeka_bulk SET heartbeat = ");
        statement.bind(time::format(time::now()))?;
        statement.push(", done = ");
        statement.bind((counts.done + counts.unchanged) as i64)?;
        statement.push(", failed = ");
        statement.bind(counts.failed as i64)?;
        statement.push(" WHERE id = ");
        statement.bind(bind_id(id))?;
        statement.push(" AND job_id = ");
        statement.bind(bind_id(job))?;
        push_names(
            &mut statement,
            " AND status IN (",
            phase.live().map(BulkStatus::as_str),
        )?;
        let (sql, arguments) = statement.into_parts();
        let done = sqlx::query_with::<DB, _>(sql, arguments)
            .execute(self.pool)
            .await?;
        if DB::rows_affected(&done) == 0 {
            return Ok(None);
        }
        Ok(self.get(id).await?.map(|row| row.status))
    }

    /// Write the heartbeat alone, for a worker in the middle of a chunk: the counts are written
    /// after the chunk ([`Self::pulse`]). False when the run no longer works under this job.
    pub async fn beat(&self, id: BulkId, job: JobId, phase: BulkPhase) -> Result<bool, DbError> {
        let mut statement = Statement::<DB>::new("UPDATE romeka_bulk SET heartbeat = ");
        statement.bind(time::format(time::now()))?;
        statement.push(" WHERE id = ");
        statement.bind(bind_id(id))?;
        statement.push(" AND job_id = ");
        statement.bind(bind_id(job))?;
        push_names(
            &mut statement,
            " AND status IN (",
            phase.live().map(BulkStatus::as_str),
        )?;
        let (sql, arguments) = statement.into_parts();
        let done = sqlx::query_with::<DB, _>(sql, arguments)
            .execute(self.pool)
            .await?;
        Ok(DB::rows_affected(&done) > 0)
    }

    /// Whether the run still works in `phase` under this job.
    pub async fn works(&self, id: BulkId, job: JobId, phase: BulkPhase) -> Result<bool, DbError> {
        let row = self.get(id).await?;
        Ok(row.is_some_and(|row| row.job_id == Some(job) && phase.live().contains(&row.status)))
    }

    /// End the run as `ending` says. False when the run no longer works under this job.
    pub async fn finish(
        &self,
        id: BulkId,
        job: JobId,
        ending: BulkEnding,
        error: Option<&str>,
    ) -> Result<bool, DbError> {
        let mut statement = Statement::<DB>::new("UPDATE romeka_bulk SET status = ");
        statement.bind(ending.status().as_str())?;
        statement.push(", ended = ");
        statement.bind(time::format(time::now()))?;
        statement.push(", error = ");
        statement.bind(error.map(str::to_string))?;
        statement.push(" WHERE id = ");
        statement.bind(bind_id(id))?;
        statement.push(" AND job_id = ");
        statement.bind(bind_id(job))?;
        push_names(
            &mut statement,
            " AND status IN (",
            ending.phase().live().map(BulkStatus::as_str),
        )?;
        let (sql, arguments) = statement.into_parts();
        let done = sqlx::query_with::<DB, _>(sql, arguments)
            .execute(self.pool)
            .await?;
        Ok(DB::rows_affected(&done) > 0)
    }

    /// The runs a job works on now, as their rows say. One whose worker is dead is among them until
    /// [`Self::settle_dead`] moves it, and one that somebody asked to stop is not.
    pub async fn working(&self) -> Result<Vec<BulkRow>, DbError> {
        let rows = sqlx::query(
            "SELECT * FROM romeka_bulk WHERE status IN ('running', 'undoing') ORDER BY id",
        )
        .fetch_all(self.pool)
        .await?;
        rows.iter().map(BulkRow::from_db_row::<DB>).collect()
    }

    /// Move every live run whose heartbeat is older than [`DEAD_AFTER`] to the state a dead
    /// worker leaves, and end its job. Each move is guarded by the heartbeat it judged, so a worker
    /// that beats in between keeps its run. Answers the runs it moved. Delete each preview older than
    /// [`PREVIEW_LASTS`] with its targets too: no run can start from it, and each preview keeps
    /// a target row per item it selected. On SQLite they stay while another writer holds the lock.
    pub async fn settle_dead(&self) -> Result<Vec<BulkId>, DbError> {
        let now = time::now();
        self.delete_expired(now - PREVIEW_LASTS).await?;
        let mut statement = Statement::<DB>::new("SELECT * FROM romeka_bulk");
        push_names(
            &mut statement,
            " WHERE status IN (",
            BulkStatus::LIVE.map(BulkStatus::as_str),
        )?;
        let (sql, arguments) = statement.into_parts();
        let rows = sqlx::query_with::<DB, _>(sql, arguments)
            .fetch_all(self.pool)
            .await?;
        let mut settled = Vec::new();
        for row in rows.iter().map(BulkRow::from_db_row::<DB>) {
            let row = row?;
            let dead = row.heartbeat.is_none_or(|beat| now - beat > DEAD_AFTER);
            let Some(end) = row.status.when_dead().filter(|_| dead) else {
                continue;
            };
            let done = sqlx::query(
                "UPDATE romeka_bulk SET status = ?, ended = ?
                 WHERE id = ? AND status = ? AND (heartbeat = ? OR heartbeat IS NULL)",
            )
            .bind(end.as_str())
            .bind(time::format(now))
            .bind(bind_id(row.id))
            .bind(row.status.as_str())
            .bind(row.heartbeat.map(time::format))
            .execute(self.pool)
            .await?;
            if DB::rows_affected(&done) > 0 {
                if let Some(job) = row.job_id {
                    self.end_job(job, end, now).await?;
                }
                settled.push(row.id);
            }
        }
        Ok(settled)
    }

    /// End the job of a run whose worker is dead, unless the job has ended.
    async fn end_job(
        &self,
        job: JobId,
        run: BulkStatus,
        now: NaiveDateTime,
    ) -> Result<(), DbError> {
        let done = sqlx::query(
            "UPDATE job SET status = 'error', ended = ?, pid = NULL
             WHERE id = ? AND status IN ('starting', 'in_progress', 'stopping')",
        )
        .bind(time::format(now))
        .bind(bind_id(job))
        .execute(self.pool)
        .await?;
        if DB::rows_affected(&done) > 0 {
            sqlx::query(DB::append_job_log())
                .bind(format!(
                    "The job process stopped: no heartbeat for two minutes. The bulk change is {}.",
                    run.as_str()
                ))
                .bind(bind_id(job))
                .execute(self.pool)
                .await?;
        }
        Ok(())
    }

    async fn delete_expired(&self, before: NaiveDateTime) -> Result<(), DbError> {
        let before = time::format(before);
        // Each read of a run comes here, and a delete of nothing takes SQLite's lock too.
        let expired = sqlx::query(
            "SELECT id FROM romeka_bulk WHERE status = 'previewed' AND created < ? LIMIT 1",
        )
        .bind(&before)
        .fetch_optional(self.pool)
        .await?;
        if expired.is_none() {
            return Ok(());
        }
        // The targets go with the run (`ON DELETE CASCADE`).
        let sql = "DELETE FROM romeka_bulk WHERE status = 'previewed' AND created < ?";
        execute_or_skip(self.pool, sql, |values| values.add(before)).await?;
        Ok(())
    }

    /// The next `limit` items after `after` that `phase` still has work on, in id order.
    pub async fn open_targets(
        &self,
        id: BulkId,
        phase: BulkPhase,
        after: Option<ItemId>,
        limit: i64,
    ) -> Result<Vec<ItemId>, DbError> {
        let mut statement =
            Statement::<DB>::new("SELECT item_id FROM romeka_bulk_target WHERE bulk_id = ");
        statement.bind(bind_id(id))?;
        statement.push(" AND item_id > ");
        statement.bind(after.map_or(0, bind_id))?;
        push_names(
            &mut statement,
            " AND state IN (",
            phase.open_targets().iter().map(|state| state.as_str()),
        )?;
        statement.push(" ORDER BY item_id LIMIT ");
        statement.bind(limit)?;
        let (sql, arguments) = statement.into_parts();
        let raw: Vec<i64> = sqlx::query_scalar_with::<DB, i64, _>(sql, arguments)
            .fetch_all(self.pool)
            .await?;
        raw.into_iter()
            .map(|raw| Ok(ItemId(new_id(raw)?)))
            .collect()
    }

    /// The next `limit` records before `before` that the undo of a delete still has work on, the
    /// highest id first. The delete took them in id order, so the last one that went comes back
    /// first and finds what it was linked to, as each one did when it went.
    pub async fn open_trash(
        &self,
        id: BulkId,
        before: Option<ItemId>,
        limit: i64,
    ) -> Result<Vec<ItemId>, DbError> {
        let raw = sqlx::query_scalar::<DB, i64>(
            "SELECT item_id FROM romeka_bulk_target
             WHERE bulk_id = ? AND item_id < ? AND state IN ('done', 'kept')
             ORDER BY item_id DESC LIMIT ?",
        )
        .bind(bind_id(id))
        .bind(before.map_or(i64::MAX, bind_id))
        .bind(limit)
        .fetch_all(self.pool)
        .await?;
        raw.into_iter()
            .map(|raw| Ok(ItemId(new_id(raw)?)))
            .collect()
    }

    pub async fn counts(&self, id: BulkId) -> Result<TargetCounts, DbError> {
        let rows = sqlx::query(
            "SELECT state, COUNT(*) AS n FROM romeka_bulk_target WHERE bulk_id = ? GROUP BY state",
        )
        .bind(bind_id(id))
        .fetch_all(self.pool)
        .await?;
        let mut counts = TargetCounts::default();
        for row in &rows {
            let state = TargetState::parse(&DB::text(row, "state")?)?;
            counts.add(state, DB::id(row, "n")?);
        }
        Ok(counts)
    }

    /// The first `limit` targets that hold a reason: those that failed, and those an undo
    /// refused. In id order.
    pub async fn failures(&self, id: BulkId, limit: i64) -> Result<Vec<BulkTargetRow>, DbError> {
        let rows = sqlx::query(
            "SELECT * FROM romeka_bulk_target WHERE bulk_id = ? AND error IS NOT NULL
             ORDER BY item_id LIMIT ?",
        )
        .bind(bind_id(id))
        .bind(limit)
        .fetch_all(self.pool)
        .await?;
        rows.iter().map(BulkTargetRow::from_db_row::<DB>).collect()
    }
}

pub(super) fn members_of<T: From<u64> + Ord>(
    members: &BTreeMap<ItemId, Vec<u64>>,
    item: ItemId,
) -> BTreeSet<T> {
    members
        .get(&item)
        .into_iter()
        .flatten()
        .map(|id| T::from(*id))
        .collect()
}

/// ` IN (a, b, c)` after `open`, over stored state names.
fn push_names<DB: Backend>(
    statement: &mut Statement<DB>,
    open: &str,
    names: impl IntoIterator<Item = &'static str>,
) -> Result<(), DbError>
where
    for<'x> &'x str: Encode<'x, DB> + Type<DB>,
{
    statement.push(open);
    for (index, name) in names.into_iter().enumerate() {
        if index > 0 {
            statement.push(", ");
        }
        statement.bind(name)?;
    }
    statement.push(")");
    Ok(())
}

/// `open` and an id list closed by `)`.
pub(super) fn push_ids<DB: Backend>(
    statement: &mut Statement<DB>,
    open: &str,
    items: &[ItemId],
) -> Result<(), DbError>
where
    for<'x> i64: Encode<'x, DB> + Type<DB>,
{
    statement.push(open);
    for (index, item) in items.iter().enumerate() {
        if index > 0 {
            statement.push(", ");
        }
        statement.bind(bind_id(*item))?;
    }
    statement.push(")");
    Ok(())
}
