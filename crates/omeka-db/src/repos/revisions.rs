//! `romeka_revision`: the count of a record's saves, and the check that a save replaces the state
//! its person saw.

use sqlx::{ColumnIndex, Decode, Encode, Executor, IntoArguments, Pool, Sqlite, Type};

use super::{bind_id, bind_opt_id};
use crate::DbError;
use crate::backend::Backend;
use crate::ids::UserId;
use crate::rows::{Counted, LastSave, Revision, Saver};
use crate::time;

/// `romeka_revision` rows.
pub struct RevisionRepo<'a, DB: Backend = Sqlite> {
    pool: &'a Pool<DB>,
}

impl<'a, DB: Backend> RevisionRepo<'a, DB>
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: IntoArguments<DB>,
    usize: ColumnIndex<DB::Row>,
    for<'x> i64: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> Option<i64>: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> &'x str: Encode<'x, DB> + Type<DB> + ColumnIndex<DB::Row>,
{
    pub fn new(pool: &'a Pool<DB>) -> Self {
        Self { pool }
    }

    /// The last counted save of a record, `None` before the first.
    pub async fn last(&self, record: Counted) -> Result<Option<LastSave>, DbError> {
        let (kind, id) = record.key();
        let row = sqlx::query(
            "SELECT revision, user_id, saved FROM romeka_revision WHERE kind = ? AND target_id = ?",
        )
        .bind(kind)
        .bind(bind_id(id))
        .fetch_optional(self.pool)
        .await?;
        row.map(|row| {
            Ok(LastSave {
                number: DB::id(&row, "revision")?,
                user: DB::opt_id::<UserId>(&row, "user_id")?,
                saved: DB::datetime(&row, "saved")?,
            })
        })
        .transpose()
    }
}

/// Count one save of a record in the caller's transaction, which has locked the record and read
/// `now` from it. One statement.
///
/// [`DbError::Stale`] when the record is not in the state that the saver saw; the caller rolls back.
///
/// The saver says whether the row exists, so the statement is an `INSERT` or an `UPDATE` and not one
/// after the other. On MySQL an `UPDATE` that finds no row locks the gap where it would be, and two
/// first saves of neighbours, each with that lock, would then wait for each other's `INSERT`.
pub(crate) async fn count_save<DB: Backend>(
    conn: &mut DB::Connection,
    record: Counted,
    now: Option<chrono::NaiveDateTime>,
    saver: Saver,
) -> Result<(), DbError>
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: IntoArguments<DB>,
    for<'x> i64: Encode<'x, DB> + Type<DB>,
    for<'x> Option<i64>: Encode<'x, DB> + Type<DB>,
    for<'x> String: Encode<'x, DB> + Type<DB>,
    for<'x> &'x str: Encode<'x, DB> + Type<DB>,
{
    let (kind, id) = record.key();
    let saved = time::format(time::now());
    let insert = "INSERT INTO romeka_revision (kind, target_id, user_id, saved, revision)
                  VALUES (?, ?, ?, ?, 1)";
    match saver.replaces {
        Some(seen) if seen.modified != now => Err(DbError::Stale),
        Some(Revision { number: 0, .. }) => {
            let first = sqlx::query(insert)
                .bind(kind)
                .bind(bind_id(id))
                .bind(bind_opt_id(saver.user))
                .bind(saved)
                .execute(conn)
                .await
                .map_err(DbError::from);
            match first {
                Err(error) if error.is_unique_violation() => Err(DbError::Stale),
                first => first.map(|_| ()),
            }
        }
        Some(Revision { number, .. }) => {
            let done = sqlx::query(
                "UPDATE romeka_revision SET revision = revision + 1, user_id = ?, saved = ?
                 WHERE kind = ? AND target_id = ? AND revision = ?",
            )
            .bind(bind_opt_id(saver.user))
            .bind(saved)
            .bind(kind)
            .bind(bind_id(id))
            .bind(bind_id(number))
            .execute(conn)
            .await?;
            if DB::rows_affected(&done) == 0 {
                return Err(DbError::Stale);
            }
            Ok(())
        }
        None => {
            let sql = format!("{insert} {}", DB::raise_revision());
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(kind)
                .bind(bind_id(id))
                .bind(bind_opt_id(saver.user))
                .bind(saved)
                .execute(conn)
                .await?;
            Ok(())
        }
    }
}
