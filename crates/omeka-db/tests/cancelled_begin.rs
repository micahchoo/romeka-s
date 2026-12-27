//! A caller that goes away while its transaction is starting must not leave it open.
//!
//! The server drops a request's future when the browser disconnects or the request times out. sqlx
//! 0.8 starts a transaction in several steps, and a drop between them gave the pool a connection
//! still inside a transaction: every other writer then got "database is locked", and a later write
//! on that connection was answered as saved and never committed.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use common::{drop_after, settled};
use omeka_db::Backend;
use omeka_db::repos::SettingRepo;
use serde_json::json;
use sqlx::Sqlite;

/// The steps of a starting transaction to drop at, many times over: which step a poll lands on
/// depends on how fast the database thread answers. Each try is checked on its own, because a
/// second dropped begin on the same connection can close it and hide the first one's leak.
fn tries() -> impl Iterator<Item = (usize, usize)> {
    (0..100).flat_map(|round| (1..=4).map(move |polls| (round, polls)))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_begin_that_is_dropped_leaves_the_database_writable() {
    let (pool, path) = common::file("cancelled-begin-lock").await;
    let other = omeka_db::open_file(&path).await.unwrap();

    for (round, polls) in tries() {
        drop_after(pool.begin_with(Sqlite::begin_write()), polls).await;
        let written = SettingRepo::new(&other).set("after", &json!(round)).await;
        assert!(
            written.is_ok(),
            "round {round}, dropped at poll {polls}: another writer is refused: {written:?}"
        );
    }
    pool.close().await;
    other.close().await;
    common::remove_db(&path);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_answered_after_a_dropped_begin_is_in_the_file() {
    let (pool, path) = common::file("cancelled-begin-lost").await;
    let other = omeka_db::open_file(&path).await.unwrap();

    for (round, polls) in tries() {
        drop_after(pool.begin_with(Sqlite::begin_write()), polls).await;
        settled(&pool).await;
        let name = format!("saved-{round}-{polls}");
        SettingRepo::new(&pool).set(&name, &json!(1)).await.unwrap();
        let read = SettingRepo::new(&other).get(&name).await.unwrap();
        assert!(read.is_some(), "{name} was answered as saved and is not");
    }
    pool.close().await;
    other.close().await;
    common::remove_db(&path);
}

/// The ordinary early return drops an open transaction. Its rollback is still queued when the
/// connection comes back, which must not look like a leaked transaction and cost a reconnect.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_transaction_dropped_after_it_began_keeps_its_connection() {
    let (pool, path) = common::file("cancelled-begin-keep").await;
    sqlx::query("CREATE TEMP TABLE this_connection (id INTEGER)")
        .execute(&pool)
        .await
        .unwrap();

    for _ in 0..200 {
        drop(pool.begin_with(Sqlite::begin_write()).await.unwrap());
        settled(&pool).await;
    }

    // The pool may have opened more, so look for the marked one among all of them.
    let mut held = Vec::new();
    let mut kept = false;
    for _ in 0..pool.size() {
        let mut conn = pool.acquire().await.unwrap();
        kept |= sqlx::query("SELECT id FROM this_connection")
            .fetch_all(&mut *conn)
            .await
            .is_ok();
        held.push(conn);
    }
    assert!(kept, "the pool closed a connection that had rolled back");
    drop(held);
    pool.close().await;
    common::remove_db(&path);
}
