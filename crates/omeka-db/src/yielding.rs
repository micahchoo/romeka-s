//! A write that gives way to another writer.
//!
//! SQLite has one write lock, and a connection waits [`BUSY_TIMEOUT`](crate::BUSY_TIMEOUT) for it.
//! A request that only reads must not wait that long to note that it happened, so such a write is
//! tried at once and skipped when the lock is taken. The next request tries again.

use sqlx::error::BoxDynError;
use sqlx::{Executor, IntoArguments, Pool};

use crate::DbError;
use crate::backend::Backend;

/// Run `sql`, with the values `bind` adds, if no other writer is in the way. The rows it changed,
/// or `None` when it was skipped and nothing was written.
///
/// MySQL and MariaDB lock rows and not the database, so there it is an ordinary statement.
pub(crate) async fn execute_or_skip<DB: Backend>(
    pool: &Pool<DB>,
    sql: &'static str,
    bind: impl FnOnce(&mut DB::Arguments) -> Result<(), BoxDynError>,
) -> Result<Option<u64>, DbError>
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: IntoArguments<DB>,
{
    let mut arguments = DB::Arguments::default();
    bind(&mut arguments).map_err(|error| DbError::Bind {
        reason: error.to_string(),
    })?;
    let Some([at_once, as_before]) = DB::lock_waits() else {
        let done = sqlx::query_with::<DB, _>(sql, arguments)
            .execute(pool)
            .await?;
        return Ok(Some(DB::rows_affected(&done)));
    };
    let pool = pool.clone();
    // In its own task: a caller that goes away in the middle would give the pool a connection that
    // waits for no lock, and a later save on it would fail at once.
    let work = tokio::spawn(async move {
        let mut conn = pool.acquire().await?;
        sqlx::query::<DB>(sqlx::AssertSqlSafe(at_once))
            .execute(&mut *conn)
            .await?;
        let done = sqlx::query_with::<DB, _>(sql, arguments)
            .execute(&mut *conn)
            .await;
        if let Err(error) = sqlx::query::<DB>(sqlx::AssertSqlSafe(as_before))
            .execute(&mut *conn)
            .await
        {
            // Its wait is unknown now, so no other caller may get it.
            let _ = conn.close().await;
            return Err(error);
        }
        done
    });
    match work.await.unwrap_or(Err(sqlx::Error::WorkerCrashed)) {
        Ok(done) => Ok(Some(DB::rows_affected(&done))),
        Err(error) if is_busy(&error) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// `SQLITE_BUSY` or one of its extended codes, which keep it in the low byte.
fn is_busy(error: &sqlx::Error) -> bool {
    const SQLITE_BUSY: u32 = 5;
    error
        .as_database_error()
        .and_then(|error| error.code()?.parse::<u32>().ok())
        .is_some_and(|code| code & 0xff == SQLITE_BUSY)
}
