//! A write that is skipped while another connection holds SQLite's lock leaves every connection
//! of the pool waiting for the lock as before, also when its caller goes away in the middle.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use std::task::Poll;
use std::time::Duration;

use omeka_db::repos::SessionRepo;
use sqlx::SqlitePool;

/// The wait each of the pool's connections has now, in milliseconds.
async fn waits(pool: &SqlitePool) -> Vec<i64> {
    let mut held = Vec::new();
    let mut waits = Vec::new();
    for _ in 0..pool.options().get_max_connections() {
        let mut conn = pool.acquire().await.unwrap();
        let wait = sqlx::query_scalar("PRAGMA busy_timeout")
            .fetch_one(&mut *conn)
            .await
            .unwrap();
        waits.push(wait);
        held.push(conn);
    }
    waits
}

#[tokio::test]
async fn a_skipped_write_leaves_the_pool_waiting_as_before() {
    let (pool, path) = common::file("skipped-write").await;
    let sessions = SessionRepo::new(&pool);
    sessions.save("s", b"data", Some(1000)).await.unwrap();
    let before = waits(&pool).await;
    assert!(before.iter().all(|wait| *wait == 5000), "{before:?}");

    let lock = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
    assert!(
        sessions.touch("s", 2000).await.unwrap(),
        "skipped, not gone"
    );
    sessions.discard("s").await.unwrap();
    lock.rollback().await.unwrap();

    assert_eq!(sessions.get("s").await.unwrap().unwrap().modified, 1000);
    assert_eq!(waits(&pool).await, before);
    common::remove_db(&path);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_caller_that_goes_away_leaves_the_pool_waiting_as_before() {
    let (pool, path) = common::file("skipped-write-dropped").await;
    let sessions = SessionRepo::new(&pool);
    sessions.save("s", b"data", Some(1000)).await.unwrap();
    let before = waits(&pool).await;

    // Each round lets the write go one step further before its caller goes away. The pool is read
    // after each, because a later write that ends would put the wait back.
    for steps in 0..40 {
        let mut touch = Box::pin(sessions.touch("s", 2000));
        for _ in 0..=steps {
            let done = std::future::poll_fn(|cx| Poll::Ready(touch.as_mut().poll(cx))).await;
            if done.is_ready() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        drop(touch);
        assert_eq!(waits(&pool).await, before, "dropped after {steps} steps");
    }

    common::remove_db(&path);
}
