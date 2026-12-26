//! `romeka_import`: the draft, its plan saves, and the endings of a run or an undo.
//!
//! A draft's plan is saved with the revision the caller edited, so two editors cannot overwrite
//! each other silently ([`PlanSave::Stale`]). The starts, the heartbeat and when a worker counts
//! as dead live in `import_lifecycle.rs`.

use serde_json::Value;
use sqlx::{ColumnIndex, Decode, Encode, Executor, IntoArguments, Pool, Sqlite, Type};

use super::import_lifecycle::{HEARTBEAT, with_member};
use super::{
    Paging, Statement, bind_id, bind_opt_id, fetch_rows, insert_id, json_text, push_paging,
};
use crate::DbError;
use crate::backend::Backend;
use crate::ids::{ImportId, JobId};
use crate::rows::{ImportEnding, ImportRow, ImportStatus, NewImport};
use crate::time;

/// What a plan save did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanSave {
    /// Stored; the plan's revision is now this.
    Saved(u64),
    /// The caller edited an older revision than this one; nothing changed.
    Stale(u64),
    /// The import has left the draft state; its plan is frozen.
    NotDraft(ImportStatus),
    Missing,
}

/// What an account may do now: its role, and whether it is active.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Standing {
    pub role: String,
    pub is_active: bool,
}

/// What the worker of an import reads after each record.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Watch {
    /// The job that runs or undoes the import; `None` once it does neither, for example because a
    /// reader found the job dead. Another job than the worker's own: the worker should stop.
    pub worker: Option<JobId>,
    pub stop_requested: bool,
    /// The account the import's job belongs to; `None` when the job has none, or it is deleted.
    pub account: Option<Standing>,
}

/// `romeka_import` rows.
pub struct ImportRepo<'a, DB: Backend = Sqlite> {
    pub(super) pool: &'a Pool<DB>,
}

impl<'a, DB: Backend> ImportRepo<'a, DB>
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    for<'q> DB::Arguments<'q>: IntoArguments<'q, DB>,
    usize: ColumnIndex<DB::Row>,
    for<'x> i64: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> Option<i64>: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> String: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> Option<String>: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> &'x str: Encode<'x, DB> + Type<DB> + ColumnIndex<DB::Row>,
{
    pub fn new(pool: &'a Pool<DB>) -> Self {
        Self { pool }
    }

    /// Store a new draft at revision 0.
    pub async fn create_draft(&self, new: &NewImport) -> Result<ImportRow, DbError> {
        let created = time::now();
        let query = sqlx::query(
            "INSERT INTO romeka_import (owner_id, sources, plan, revision, status, copied_from, created, saved)
             VALUES (?, ?, ?, 0, 'draft', ?, ?, ?)",
        )
        .bind(bind_opt_id(new.owner_id))
        .bind(json_text(&new.sources)?)
        .bind(json_text(&new.plan)?)
        .bind(bind_opt_id(new.copied_from))
        .bind(time::format(created))
        .bind(time::format(created));
        let id = ImportId(insert_id(query, self.pool).await?);
        Ok(ImportRow {
            id,
            owner_id: new.owner_id,
            sources: new.sources.clone(),
            plan: new.plan.clone(),
            ran_plan: None,
            revision: 0,
            status: ImportStatus::Draft,
            job_id: None,
            summary: None,
            stop_requested: false,
            copied_from: new.copied_from,
            created,
            saved: created,
            finished: None,
        })
    }

    pub async fn get(&self, id: ImportId) -> Result<Option<ImportRow>, DbError> {
        let row = sqlx::query("SELECT * FROM romeka_import WHERE id = ?")
            .bind(bind_id(id))
            .fetch_optional(self.pool)
            .await?;
        row.as_ref().map(ImportRow::from_db_row::<DB>).transpose()
    }

    /// One page of the history, newest first.
    pub async fn page(&self, paging: &Paging) -> Result<Vec<ImportRow>, DbError> {
        let mut statement = Statement::<DB>::new("SELECT * FROM romeka_import ORDER BY id DESC");
        push_paging(&mut statement, paging)?;
        let (sql, arguments) = statement.into_parts();
        let rows = fetch_rows(&sql, arguments, self.pool).await?;
        rows.iter().map(ImportRow::from_db_row::<DB>).collect()
    }

    /// How many imports the history holds.
    pub async fn count(&self) -> Result<u64, DbError> {
        let row = sqlx::query("SELECT COUNT(*) AS n FROM romeka_import")
            .fetch_one(self.pool)
            .await?;
        DB::id(&row, "n")
    }

    /// Every draft, by id: the staging sweep looks for orphan parts in these even when no
    /// upload row is left.
    pub async fn draft_ids(&self) -> Result<Vec<ImportId>, DbError> {
        let rows = sqlx::query("SELECT id FROM romeka_import WHERE status = 'draft' ORDER BY id")
            .fetch_all(self.pool)
            .await?;
        rows.iter().map(|row| DB::id(row, "id")).collect()
    }

    /// The import a run or an undo is working, if any. The derivative worker reads this to keep
    /// off the machine while an import holds it.
    pub async fn busy_id(&self) -> Result<Option<ImportId>, DbError> {
        let row = sqlx::query(
            "SELECT id FROM romeka_import WHERE status IN ('running', 'undoing')
             ORDER BY id LIMIT 1",
        )
        .fetch_optional(self.pool)
        .await?;
        row.as_ref().map(|row| DB::id(row, "id")).transpose()
    }

    /// Replace a draft's plan, if `revision` is the one stored. One statement, so two saves of
    /// the same revision cannot both land.
    pub async fn save_plan(
        &self,
        id: ImportId,
        plan: &Value,
        revision: u64,
    ) -> Result<PlanSave, DbError> {
        let done = sqlx::query(
            "UPDATE romeka_import SET plan = ?, revision = revision + 1, saved = ?
             WHERE id = ? AND status = 'draft' AND revision = ?",
        )
        .bind(json_text(plan)?)
        .bind(time::format(time::now()))
        .bind(bind_id(id))
        .bind(bind_id(revision))
        .execute(self.pool)
        .await?;
        if DB::rows_affected(&done) > 0 {
            return Ok(PlanSave::Saved(revision + 1));
        }
        Ok(match self.get(id).await? {
            None => PlanSave::Missing,
            Some(row) if row.status != ImportStatus::Draft => PlanSave::NotDraft(row.status),
            Some(row) => PlanSave::Stale(row.revision),
        })
    }

    /// Delete an import that is still a draft, with everything it holds. False when it is
    /// missing or has started.
    pub async fn delete_draft(&self, id: ImportId) -> Result<bool, DbError> {
        let done = sqlx::query("DELETE FROM romeka_import WHERE id = ? AND status = 'draft'")
            .bind(bind_id(id))
            .execute(self.pool)
            .await?;
        Ok(DB::rows_affected(&done) > 0)
    }

    /// Link the job that works on the import.
    pub async fn set_job(&self, id: ImportId, job: JobId) -> Result<bool, DbError> {
        let done = sqlx::query("UPDATE romeka_import SET job_id = ? WHERE id = ?")
            .bind(bind_id(job))
            .bind(bind_id(id))
            .execute(self.pool)
            .await?;
        Ok(DB::rows_affected(&done) > 0)
    }

    /// Ask the running or undoing job to stop after the resource in hand. One member, no
    /// heartbeat: only the worker proves it is alive, so a request cannot extend the life of a
    /// dead import. False unless the import is `running` or `undoing`.
    pub async fn request_stop(&self, id: ImportId) -> Result<bool, DbError> {
        let done = sqlx::query(
            "UPDATE romeka_import SET stop_requested = 1
             WHERE id = ? AND status IN ('running', 'undoing')",
        )
        .bind(bind_id(id))
        .execute(self.pool)
        .await?;
        Ok(DB::rows_affected(&done) > 0)
    }

    /// Whether a stop was asked for since the run started. False for a missing import.
    pub async fn stop_requested(&self, id: ImportId) -> Result<bool, DbError> {
        let row = sqlx::query("SELECT stop_requested FROM romeka_import WHERE id = ?")
            .bind(bind_id(id))
            .fetch_optional(self.pool)
            .await?;
        row.map_or(Ok(false), |row| DB::boolean(&row, "stop_requested"))
    }

    /// What the worker reads after each record: whether a stop was asked for since the run started,
    /// and the account its job belongs to as it is now. One statement, because it runs once for
    /// each record of an import.
    pub async fn watch(&self, id: ImportId) -> Result<Watch, DbError> {
        let row = sqlx::query(
            "SELECT i.status, i.job_id, i.stop_requested, u.role, u.is_active
             FROM romeka_import i
             LEFT JOIN job j ON j.id = i.job_id
             LEFT JOIN user u ON u.id = j.owner_id
             WHERE i.id = ?",
        )
        .bind(bind_id(id))
        .fetch_optional(self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(Watch::default());
        };
        let account = match DB::opt_text(&row, "role")? {
            Some(role) => Some(Standing {
                role,
                is_active: DB::boolean(&row, "is_active")?,
            }),
            None => None,
        };
        let working = matches!(
            ImportStatus::parse(&DB::text(&row, "status")?)?,
            ImportStatus::Running | ImportStatus::Undoing
        );
        Ok(Watch {
            worker: DB::opt_id(&row, "job_id")?.filter(|_| working),
            stop_requested: DB::boolean(&row, "stop_requested")?,
            account,
        })
    }

    /// Replace the summary. Only a working job writes it, so the write is also its heartbeat
    /// ([`HEARTBEAT`]): replacing the summary never leaves a running import without one.
    pub async fn set_summary(&self, id: ImportId, summary: &Value) -> Result<bool, DbError> {
        let stamped = with_member(
            Some(summary.clone()),
            HEARTBEAT,
            Value::String(time::format(time::now())),
        );
        let done = sqlx::query("UPDATE romeka_import SET summary = ? WHERE id = ?")
            .bind(json_text(&stamped)?)
            .bind(bind_id(id))
            .execute(self.pool)
            .await?;
        Ok(DB::rows_affected(&done) > 0)
    }

    /// End a run or an undo with its finish time. False unless the import is in the state the
    /// ending ends, so a worker a reader already found dead cannot overwrite that record.
    pub async fn finish(&self, id: ImportId, ending: ImportEnding) -> Result<bool, DbError> {
        let done = sqlx::query(
            "UPDATE romeka_import SET status = ?, finished = ? WHERE id = ? AND status = ?",
        )
        .bind(ending.status().as_str())
        .bind(time::format(time::now()))
        .bind(bind_id(id))
        .bind(ending.ends().as_str())
        .execute(self.pool)
        .await?;
        Ok(DB::rows_affected(&done) > 0)
    }
}
