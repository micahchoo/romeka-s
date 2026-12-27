//! The heartbeat of an import's job while one step of it goes on.
//!
//! A job writes its heartbeat after each record, and beside its work while a record goes on, because
//! one record can hold a file that takes minutes to copy or to download. The heartbeat and the work
//! are one task: a process that is gone says nothing.

use std::convert::Infallible;
use std::future::{Future, poll_fn};
use std::pin::pin;
use std::time::Duration;

use omeka_db::Backend;
use omeka_db::ids::{ImportId, JobId};
use omeka_db::repos::{HEARTBEAT_EVERY, ImportRepo};
use sqlx::{ColumnIndex, Decode, Encode, Executor, IntoArguments, Pool, Type};

/// Answer what `work` answers, and until then say that `job` works on `import`.
pub(super) async fn beside<DB, W>(
    pool: &Pool<DB>,
    import: ImportId,
    job: JobId,
    work: W,
) -> W::Output
where
    W: Future,
    DB: Backend,
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: IntoArguments<DB>,
    usize: ColumnIndex<DB::Row>,
    for<'x> i64: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> Option<i64>: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> String: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> Option<String>: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> &'x str: Encode<'x, DB> + Type<DB> + ColumnIndex<DB::Row>,
{
    beside_every(HEARTBEAT_EVERY, pool, import, job, work).await
}

async fn beside_every<DB, W>(
    every: Duration,
    pool: &Pool<DB>,
    import: ImportId,
    job: JobId,
    work: W,
) -> W::Output
where
    W: Future,
    DB: Backend,
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: IntoArguments<DB>,
    usize: ColumnIndex<DB::Row>,
    for<'x> i64: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> Option<i64>: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> String: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> Option<String>: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> &'x str: Encode<'x, DB> + Type<DB> + ColumnIndex<DB::Row>,
{
    let mut work = pin!(work);
    let mut alive = pin!(say_alive(every, pool, import, job));
    // Both go on: on SQLite the heartbeat waits for a transaction of the work.
    poll_fn(|context| {
        let done = work.as_mut().poll(context);
        if done.is_pending() {
            let _ = alive.as_mut().poll(context);
        }
        done
    })
    .await
}

async fn say_alive<DB>(every: Duration, pool: &Pool<DB>, import: ImportId, job: JobId) -> Infallible
where
    DB: Backend,
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: IntoArguments<DB>,
    usize: ColumnIndex<DB::Row>,
    for<'x> i64: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> Option<i64>: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> String: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> Option<String>: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> &'x str: Encode<'x, DB> + Type<DB> + ColumnIndex<DB::Row>,
{
    loop {
        tokio::time::sleep(every).await;
        // The work meets the same failure at its next write, and ends when the import is no longer
        // this job's.
        let _ = ImportRepo::<DB>::new(pool).heartbeat(import, job).await;
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use omeka_db::repos::{HEARTBEAT, JobRepo};
    use omeka_db::rows::{NewImport, NewJob};
    use serde_json::json;

    use super::*;

    const LONG_AGO: &str = "2000-01-01 00:00:00";

    #[tokio::test]
    async fn one_long_step_does_not_make_the_job_silent() {
        let pool = omeka_db::open_memory().await.unwrap();
        omeka_db::migrate(&pool).await.unwrap();
        let imports = ImportRepo::new(&pool);
        let new = NewImport {
            owner_id: None,
            sources: json!([]),
            plan: json!({}),
            copied_from: None,
        };
        let import = imports.create_draft(&new).await.unwrap().id;
        imports.start_run(import, 0).await.unwrap();
        let new = NewJob {
            owner_id: None,
            class: "Import".into(),
            status: Some("in_progress".into()),
            pid: None,
            args: None,
            log: None,
            started: None,
        };
        let job = JobRepo::new(&pool).create(&new).await.unwrap().id;
        imports.set_job(import, job).await.unwrap();
        imports.set_summary(import, &json!({})).await.unwrap();
        sqlx::query("UPDATE romeka_import SET summary = json_set(summary, '$.heartbeat', ?)")
            .bind(LONG_AGO)
            .execute(&pool)
            .await
            .unwrap();

        // The step ends when the job has said that it is alive, or never.
        let step = async {
            loop {
                let row = imports.get(import).await.unwrap().unwrap();
                if row.summary.unwrap()[HEARTBEAT] != LONG_AGO {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        };
        let step = beside_every(Duration::from_millis(5), &pool, import, job, step);
        tokio::time::timeout(Duration::from_secs(30), step)
            .await
            .unwrap();
    }
}
