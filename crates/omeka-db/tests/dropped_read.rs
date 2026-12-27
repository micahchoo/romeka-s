//! A read whose caller goes away must stop, and nothing else may.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use std::path::Path;
use std::time::Duration;

use omeka_db::repos::SettingRepo;
use omeka_db::{Backend, stop_reads_when_dropped};
use serde_json::json;
use sqlx::pool::PoolConnection;
use sqlx::{Connection, Sqlite, SqliteExecutor, SqlitePool};
use tokio::sync::Notify;

/// Counts to `n` and gives no row before the end, as a search that sorts or counts does.
async fn count_to(db: impl SqliteExecutor<'_>, n: i64) -> i64 {
    sqlx::query_scalar(
        "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < ?)
         SELECT count(*) FROM c",
    )
    .bind(n)
    .fetch_one(db)
    .await
    .unwrap()
}

/// Every connection the pool may have, at the same time.
async fn take_all(pool: &SqlitePool) -> Vec<PoolConnection<Sqlite>> {
    let mut held = Vec::new();
    for _ in 0..pool.options().get_max_connections() {
        held.push(pool.acquire().await.unwrap());
    }
    held
}

/// Tens of seconds of work, against the five seconds a connection has to come back.
const ENDLESS: i64 = 200_000_000;
/// Enough steps that a handler left behind would stop it, short enough to wait for.
const LONG: i64 = 5_000_000;
const SOON: Duration = Duration::from_millis(100);

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dropped_read_gives_its_connection_back() {
    let (pool, path) = common::file("dropped-read").await;
    common::settled(&pool).await;
    let mut idle = Vec::new();
    for _ in 0..pool.size() {
        idle.push(pool.acquire().await.unwrap());
    }
    // With the idle ones taken the first read opens a connection. The second reuses one.
    for others in [idle, Vec::new()] {
        let started = Notify::new();
        let read = stop_reads_when_dropped(async {
            let mut conn = pool.acquire().await.unwrap();
            started.notify_one();
            count_to(&mut *conn, ENDLESS).await
        });
        leave_soon_after(&started, read).await;
        drop(others);
        back_in_the_pool(&pool).await;
    }
    pool.close().await;
    common::remove_db(&path);
}

/// The handler belongs to one checkout. The next caller, a job or a write, must not inherit it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_next_caller_on_the_connection_is_not_stopped() {
    let (pool, path) = common::file("dropped-read-next").await;
    // Every connection serves a read whose caller then ends, so the next call reuses one of them.
    drop(stop_reads_when_dropped(take_all(&pool)).await);
    assert_eq!(count_to(&pool, LONG).await, LONG);

    let (jobs, mut started) = (pool.clone(), None);
    stop_reads_when_dropped(async {
        started = Some(tokio::spawn(async move { count_to(&jobs, LONG).await }));
    })
    .await;
    let counted = started.unwrap().await.unwrap();
    assert_eq!(counted, LONG, "spawned work outlives the request");
    pool.close().await;
    common::remove_db(&path);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_that_is_waited_for_runs_to_its_end() {
    let (pool, path) = common::file("dropped-read-whole").await;
    assert_eq!(stop_reads_when_dropped(count_to(&pool, LONG)).await, LONG);
    pool.close().await;
    common::remove_db(&path);
}

/// A read stopped inside a transaction leaves the transaction to its ordinary rollback, and the
/// connection stays in the pool.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_stopped_in_a_transaction_keeps_its_connection() {
    let (pool, path) = common::file("dropped-read-transaction").await;
    common::settled(&pool).await;
    let connections = pool.size();

    let started = Notify::new();
    let read = stop_reads_when_dropped(async {
        let mut tx = pool.begin_with(Sqlite::begin_write()).await.unwrap();
        started.notify_one();
        count_to(&mut *tx, ENDLESS).await
    });
    leave_soon_after(&started, read).await;
    back_in_the_pool(&pool).await;

    assert_eq!(pool.size(), connections, "the connection was closed");
    assert_saves(&pool, &path).await;
    pool.close().await;
    common::remove_db(&path);
}

/// Some GET requests write a little, for example to settle a run whose worker died. SQLite answers
/// a stopped write by ending the whole transaction, which sqlx does not learn of: the pool must not
/// hand that connection out again, and none of the transaction may be saved.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_stopped_in_a_transaction_saves_nothing() {
    let (pool, path) = common::file("dropped-write-transaction").await;

    let started = Notify::new();
    let write = stop_reads_when_dropped(async {
        let mut tx = pool.begin_with(Sqlite::begin_write()).await.unwrap();
        let first = "INSERT INTO setting (id, value) VALUES ('half', '1')";
        sqlx::query(first).execute(&mut *tx).await.unwrap();
        started.notify_one();
        sqlx::query(
            "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < ?)
             INSERT INTO setting (id, value) SELECT 'counted', count(*) FROM c",
        )
        .bind(ENDLESS)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
    });
    leave_soon_after(&started, write).await;
    back_in_the_pool(&pool).await;

    let half = SettingRepo::new(&pool).get("half").await.unwrap();
    assert_eq!(half, None, "half of the transaction was saved");
    assert_saves(&pool, &path).await;
    pool.close().await;
    common::remove_db(&path);
}

/// Drop `work` in the middle of the long statement that follows `started`.
async fn leave_soon_after(started: &Notify, work: impl Future) {
    tokio::select! {
        _ = work => panic!("the statement ended before its caller left"),
        () = async { started.notified().await; tokio::time::sleep(SOON).await } => {}
    }
}

async fn back_in_the_pool(pool: &SqlitePool) {
    tokio::time::timeout(Duration::from_secs(5), common::settled(pool))
        .await
        .expect("the connection did not come back");
}

/// Every connection of `pool` starts a transaction, and another process can read what it saved.
async fn assert_saves(pool: &SqlitePool, path: &Path) {
    let other = omeka_db::open_file(path).await.unwrap();
    for (n, mut conn) in take_all(pool).await.into_iter().enumerate() {
        let name = format!("saved-{n}");
        let mut tx = conn.begin_with(Sqlite::begin_write()).await.unwrap();
        sqlx::query("INSERT INTO setting (id, value) VALUES (?, '1')")
            .bind(&name)
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let read = SettingRepo::new(&other).get(&name).await.unwrap();
        assert_eq!(read, Some(json!(1)), "{name} was answered as saved");
    }
    other.close().await;
}
