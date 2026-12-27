//! `settle_dead_jobs`, which `romeka serve` runs as it starts: the jobs a stopped server left
//! behind end as `error`, and a job that may still run keeps its status.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use chrono::{Duration, Utc};
use omeka_db::ids::JobId;
use omeka_db::repos::{ImportRepo, JobRepo};
use omeka_db::rows::{NewImport, NewJob};
use sqlx::SqlitePool;

async fn job(pool: &SqlitePool, status: &str, pid: Option<String>, minutes_ago: i64) -> JobId {
    JobRepo::new(pool)
        .create(&NewJob {
            owner_id: None,
            pid,
            status: Some(status.to_string()),
            class: "Omeka\\Job\\BatchUpdate".to_string(),
            args: None,
            log: None,
            started: Some((Utc::now() - Duration::minutes(minutes_ago)).naive_utc()),
        })
        .await
        .unwrap()
        .id
}

async fn status_and_log(pool: &SqlitePool, id: JobId) -> (String, Option<String>) {
    let row = JobRepo::new(pool).get(id).await.unwrap().unwrap();
    (row.status.unwrap(), row.log)
}

#[tokio::test]
async fn a_restart_ends_the_jobs_that_cannot_finish_and_keeps_the_rest() {
    let pool = omeka_db::open_memory().await.unwrap();
    omeka_db::migrate(&pool).await.unwrap();
    let alive = Some(std::process::id().to_string());
    // Past Linux's largest `pid_max` (2^22), so no process ever has it.
    let gone = Some("4194305".to_string());

    let crashed = job(&pool, "in_progress", gone.clone(), 30).await;
    let stopping = job(&pool, "stopping", gone, 30).await;
    let queued = job(&pool, "starting", None, 30).await;
    let running = job(&pool, "in_progress", alive, 30).await;
    let just_composed = job(&pool, "starting", None, 0).await;
    let finished = job(&pool, "completed", Some("4194305".to_string()), 30).await;

    omeka_server::settle_dead_jobs(&pool.clone().into()).await;

    let died = Some("the job's process 4194305 ended before the job did\n".to_string());
    assert_eq!(
        status_and_log(&pool, crashed).await,
        ("error".to_string(), died.clone())
    );
    assert_eq!(
        status_and_log(&pool, stopping).await,
        ("error".to_string(), died)
    );
    assert_eq!(
        status_and_log(&pool, queued).await,
        (
            "error".to_string(),
            Some("the server stopped before the job started\n".to_string())
        )
    );
    assert_eq!(status_and_log(&pool, running).await.0, "in_progress");
    assert_eq!(
        status_and_log(&pool, just_composed).await.0,
        "starting",
        "a job another command composed a moment ago is about to run"
    );
    assert_eq!(
        status_and_log(&pool, finished).await,
        ("completed".to_string(), None)
    );

    omeka_server::settle_dead_jobs(&pool.clone().into()).await;
    let (_, log) = status_and_log(&pool, crashed).await;
    assert_eq!(
        log.unwrap().lines().count(),
        1,
        "a second run finds nothing left to do"
    );
}

/// A job that dies just before a restart is younger than the margin of the first look.
#[tokio::test]
async fn the_second_look_ends_a_job_composed_just_before_the_restart() {
    let pool = omeka_db::open_memory().await.unwrap();
    omeka_db::migrate(&pool).await.unwrap();
    let compose = async |seconds_ago: i64| {
        JobRepo::new(&pool)
            .create(&NewJob {
                owner_id: None,
                pid: None,
                status: Some("starting".to_string()),
                class: "Omeka\\Job\\BatchUpdate".to_string(),
                args: None,
                log: None,
                started: Some((Utc::now() - Duration::seconds(seconds_ago)).naive_utc()),
            })
            .await
            .unwrap()
            .id
    };
    let died = compose(20).await;
    omeka_server::settle_dead_jobs(&pool.clone().into()).await;
    let later = omeka_server::settle_dead_jobs_later(
        &pool.clone().into(),
        std::time::Duration::from_millis(1100),
    );
    let own = compose(0).await;
    assert_eq!(status_and_log(&pool, died).await.0, "starting");

    later.await;

    assert_eq!(status_and_log(&pool, died).await.0, "error");
    assert_eq!(
        status_and_log(&pool, own).await.0,
        "starting",
        "this server composed it, and its own queue may hold it"
    );
}

/// An import or a bulk change proves that it lives with its heartbeat. A server that starts while
/// one runs in another container, where it cannot see the process, leaves it alone, and ends one
/// whose heartbeat is old.
#[tokio::test]
async fn a_restart_leaves_a_job_whose_heartbeat_is_fresh() {
    let sqlite = omeka_db::open_memory().await.unwrap();
    omeka_db::migrate(&sqlite).await.unwrap();
    let pool = omeka_db::DbPool::from(sqlite.clone());
    let imports = ImportRepo::new(&sqlite);
    let jobs = JobRepo::new(&sqlite);
    let running = async |class: &str, args: serde_json::Value| {
        jobs.create(&NewJob {
            owner_id: None,
            pid: Some("4194305".to_string()),
            status: Some("in_progress".to_string()),
            class: class.to_string(),
            args: Some(args),
            log: None,
            started: Some((Utc::now() - Duration::minutes(30)).naive_utc()),
        })
        .await
        .unwrap()
        .id
    };
    let status = async |id| jobs.status(id).await.unwrap().unwrap();

    let draft = imports
        .create_draft(&NewImport {
            owner_id: None,
            sources: serde_json::json!([]),
            plan: serde_json::json!({}),
            copied_from: None,
        })
        .await
        .unwrap();
    imports.start_run(draft.id, draft.revision).await.unwrap();
    let import = running(
        "Romeka\\Job\\ImportRun",
        serde_json::json!({ "importId": draft.id.0 }),
    )
    .await;
    imports.set_job(draft.id, import).await.unwrap();
    assert!(imports.heartbeat(draft.id, import).await.unwrap());
    let bulk = running("Romeka\\Job\\BulkRun", serde_json::json!({ "bulkId": 7 })).await;
    sqlx::query(
        "INSERT INTO romeka_bulk
             (id, kind, query, change_json, status, total, job_id, created, heartbeat)
         VALUES (7, 'edit', '{}', '{}', 'running', 1, ?, datetime('now'), datetime('now'))",
    )
    .bind(bulk.0 as i64)
    .execute(&sqlite)
    .await
    .unwrap();

    omeka_server::settle_dead_jobs(&pool).await;
    omeka_server::settle_bulk_runs(&pool).await;
    assert_eq!(status(import).await, "in_progress");
    assert_eq!(status(bulk).await, "in_progress");
    assert_eq!(imports.settle_dead().await.unwrap(), []);

    for sql in [
        "UPDATE romeka_import SET summary = json_set(summary, '$.heartbeat', '2000-01-01 00:00:00')",
        "UPDATE romeka_bulk SET heartbeat = '2000-01-01 00:00:00'",
    ] {
        sqlx::query(sql).execute(&sqlite).await.unwrap();
    }
    // Whoever reads the runs next, without another restart.
    omeka_server::settle_bulk_runs(&pool).await;
    assert_eq!(imports.settle_dead().await.unwrap(), [draft.id]);
    assert_eq!(status(import).await, "error");
    assert_eq!(status(bulk).await, "error");
    let log = jobs.get(bulk).await.unwrap().unwrap().log.unwrap();
    assert!(log.contains("no heartbeat for two minutes"), "{log}");
}

/// A run whose process is gone and whose heartbeat is old is ended as the server starts, and so is
/// a job of an import that has already ended: nothing beats for it any more.
#[tokio::test]
async fn a_restart_ends_an_import_job_that_nothing_beats_for() {
    let pool = omeka_db::open_memory().await.unwrap();
    omeka_db::migrate(&pool).await.unwrap();
    let id = JobRepo::new(&pool)
        .create(&NewJob {
            owner_id: None,
            pid: Some("4194305".to_string()),
            status: Some("in_progress".to_string()),
            class: "Romeka\\Job\\ImportRun".to_string(),
            args: Some(serde_json::json!({ "importId": 1 })),
            log: None,
            started: None,
        })
        .await
        .unwrap()
        .id;
    omeka_server::settle_dead_jobs(&pool.clone().into()).await;
    assert_eq!(status_and_log(&pool, id).await.0, "error");
}
