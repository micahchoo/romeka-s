//! `romeka_request_key`: which record a create with a key made, so that the same create sent again
//! makes no second one.

use chrono::NaiveDateTime;
use sqlx::{ColumnIndex, Decode, Encode, Executor, IntoArguments, Pool, Sqlite, Type};

use super::bind_id;
use crate::DbError;
use crate::backend::Backend;
use crate::ids::ResourceId;
use crate::rows::{MadeByKey, RequestKey};
use crate::time;

/// `romeka_request_key` rows.
pub struct RequestKeyRepo<'a, DB: Backend = Sqlite> {
    pool: &'a Pool<DB>,
}

impl<'a, DB: Backend> RequestKeyRepo<'a, DB>
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: IntoArguments<DB>,
    usize: ColumnIndex<DB::Row>,
    for<'x> i64: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> String: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> &'x str: Encode<'x, DB> + Type<DB> + ColumnIndex<DB::Row>,
{
    pub fn new(pool: &'a Pool<DB>) -> Self {
        Self { pool }
    }

    /// What the user's key made, `None` for a new key.
    pub async fn made(&self, key: &RequestKey) -> Result<Option<MadeByKey>, DbError> {
        let row = sqlx::query(
            "SELECT body_hash, target_id FROM romeka_request_key
             WHERE user_id = ? AND request_key = ?",
        )
        .bind(bind_id(key.user))
        .bind(key.key.as_str())
        .fetch_optional(self.pool)
        .await?;
        row.map(|row| {
            Ok(MadeByKey {
                body_hash: sqlx::Row::try_get(&row, "body_hash")?,
                target: DB::id(&row, "target_id")?,
            })
        })
        .transpose()
    }

    /// Remove the keys that came before `time`, and say how many.
    pub async fn forget_before(&self, time: NaiveDateTime) -> Result<u64, DbError> {
        let done = sqlx::query("DELETE FROM romeka_request_key WHERE created < ?")
            .bind(time::format(time))
            .execute(self.pool)
            .await?;
        Ok(DB::rows_affected(&done))
    }
}

/// Store in the create's own transaction that `key` made `target`: both are stored or neither is.
///
/// [`DbError::Repeated`] when the key made a record already. A create that runs at the same time
/// waits here until the first one ends.
pub(crate) async fn remember<DB: Backend>(
    conn: &mut DB::Connection,
    key: Option<&RequestKey>,
    target: ResourceId,
) -> Result<(), DbError>
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: IntoArguments<DB>,
    for<'x> i64: Encode<'x, DB> + Type<DB>,
    for<'x> String: Encode<'x, DB> + Type<DB>,
    for<'x> &'x str: Encode<'x, DB> + Type<DB>,
{
    let Some(key) = key else {
        return Ok(());
    };
    let stored = sqlx::query(
        "INSERT INTO romeka_request_key (user_id, request_key, body_hash, target_id, created)
         VALUES (?, ?, ?, ?, ?)",
    )
    .bind(bind_id(key.user))
    .bind(key.key.as_str())
    .bind(key.body_hash.as_str())
    .bind(bind_id(target))
    .bind(time::format(time::now()))
    .execute(conn)
    .await
    .map_err(DbError::from);
    match stored {
        Err(error) if error.is_unique_violation() => Err(DbError::Repeated),
        stored => stored.map(|_| ()),
    }
}
