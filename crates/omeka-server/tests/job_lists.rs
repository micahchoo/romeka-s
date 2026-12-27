//! A list of jobs, and the latest file check, read only what the jobs they show left behind. A check
//! keeps its result in `args` and its lines in `log`, and an archive keeps every check it ran.
//!
//! A stored text that cannot be decoded shows what was read: reading it fails the request.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use axum::http::StatusCode;
use common::{get, header, router, seeded_pool, send};
use serde_json::{Value, json};
use sqlx::SqlitePool;

const CHECK: &str = "Romeka\\Job\\FixityCheck";
const UNREADABLE: &str = "not JSON";

/// Store an ended job and answer its id.
async fn job(pool: &SqlitePool, class: &str, status: &str, args: &str) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO job (status, class, args, started, ended) \
         VALUES (?, ?, ?, '2026-01-01 00:00:00', '2026-01-01 00:00:05') RETURNING id",
    )
    .bind(status)
    .bind(class)
    .bind(args)
    .fetch_one(pool)
    .await
    .unwrap()
}

fn result_of(media: u64) -> String {
    json!({"result": {"ok": [[media, media]], "differs": [], "missing": [], "unreadable": []}})
        .to_string()
}

async fn ask(pool: &SqlitePool, uri: &str) -> Value {
    let answer = send(router(pool.clone()), get(uri, true)).await;
    assert_eq!(answer.status, StatusCode::OK, "{uri}: {}", answer.body);
    answer.json()
}

#[tokio::test]
async fn a_page_of_jobs_reads_the_args_of_its_own_jobs_and_no_log() {
    let (pool, _seed) = seeded_pool().await;
    job(&pool, "old", "completed", UNREADABLE).await;
    let first = job(&pool, "b", "completed", r#"{"n":1}"#).await;
    let second = job(&pool, "a", "error", r#"{"n":2}"#).await;
    sqlx::query("UPDATE job SET log = CAST(x'ff' AS TEXT)")
        .execute(&pool)
        .await
        .unwrap();

    let uri = "/api/jobs?per_page=2&sort_by=id&sort_order=desc";
    let answer = send(router(pool.clone()), get(uri, true)).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    assert_eq!(header(&answer, "omeka-s-total-results"), Some("3"));
    let shown = |page: &Value| -> Vec<(i64, i64)> {
        let jobs = page.as_array().unwrap().iter();
        jobs.map(|job| {
            (
                job["o:id"].as_i64().unwrap(),
                job["o:args"]["n"].as_i64().unwrap(),
            )
        })
        .collect()
    };
    assert_eq!(shown(&answer.json()), [(second, 2), (first, 1)]);
    // Each job keeps its own args when the order is not the order of the ids.
    let by_class = ask(&pool, "/api/jobs?per_page=2&sort_by=class").await;
    assert_eq!(shown(&by_class), [(second, 2), (first, 1)]);
}

#[tokio::test]
async fn the_latest_check_reads_no_older_result() {
    let (pool, seed) = seeded_pool().await;
    let media = seed.media.0;
    job(&pool, CHECK, "completed", UNREADABLE).await;
    let latest = job(&pool, CHECK, "completed", &result_of(media)).await;
    // Newer, and ended before it had a result.
    job(&pool, CHECK, "error", "{}").await;

    let answer = ask(&pool, "/api/romeka/fixity").await;
    assert_eq!(answer["check"]["job"], latest, "{answer}");
    assert_eq!(answer["check"]["ok"], 1, "{answer}");
    let listed = ask(&pool, "/api/media?romeka_fixity=ok").await;
    assert_eq!(listed.as_array().unwrap().len(), 1, "{listed}");
}
