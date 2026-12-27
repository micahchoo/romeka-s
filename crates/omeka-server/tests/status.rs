//! `GET /api/romeka/status` and `PUT /api/romeka/status/backup` through HTTP.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use std::path::Path;

use axum::Router;
use axum::http::StatusCode;
use common::{caller, json_request, request, router_with_store, send};
use omeka_api::status::record_backup;
use omeka_db::ids::JobId;
use omeka_db::repos::{ItemRepo, JobRepo, MediaRepo};
use omeka_db::rows::{NewItem, NewJob, NewMedia};
use omeka_db::with_db;
use omeka_media::store::FileStore;
use serde_json::{Value, json};
use sqlx::SqlitePool;

struct World {
    app: Router,
    pool: SqlitePool,
    files: tempfile::TempDir,
    admin: String,
}

/// An installation with nothing in it, and one administrator.
async fn world() -> World {
    let pool = omeka_db::open_memory().await.unwrap();
    omeka_db::migrate(&pool).await.unwrap();
    let files = tempfile::tempdir().unwrap();
    World {
        app: router_with_store(pool.clone(), FileStore::new(files.path(), "/files")),
        admin: caller(&pool, "site_admin").await.key,
        pool,
        files,
    }
}

impl World {
    async fn status(&self) -> Value {
        let uri = format!("/api/romeka/status?{}", self.admin);
        let answer = send(self.app.clone(), request("GET", &uri)).await;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
        answer.json()
    }

    async fn add_original(&self, name: &str) {
        let item = ItemRepo::new(&self.pool)
            .create(&NewItem::default())
            .await
            .unwrap()
            .id();
        MediaRepo::new(&self.pool)
            .create(&NewMedia {
                item_id: item,
                ingester: "upload".to_string(),
                renderer: "file".to_string(),
                storage_id: Some(name.to_string()),
                extension: Some("jpg".to_string()),
                has_original: true,
                ..NewMedia::default()
            })
            .await
            .unwrap();
    }

    async fn add_job(&self, class: &str, status: &str) -> JobId {
        let job = JobRepo::new(&self.pool)
            .create(&job(class))
            .await
            .unwrap()
            .id;
        JobRepo::new(&self.pool).finish(job, status).await.unwrap();
        job
    }

    async fn age(&self, sql: &'static str) {
        let done = sqlx::query(sql).execute(&self.pool).await.unwrap();
        assert!(done.rows_affected() > 0, "{sql}");
    }
}

fn job(class: &str) -> NewJob {
    NewJob {
        class: class.to_string(),
        owner_id: None,
        args: None,
        pid: None,
        status: None,
        log: None,
        started: None,
    }
}

fn store_file(files: &Path, name: &str) {
    std::fs::create_dir_all(files.join("original")).unwrap();
    std::fs::write(files.join(format!("original/{name}.jpg")), b"bytes").unwrap();
}

#[tokio::test]
async fn a_new_installation_has_no_problem() {
    let world = world().await;

    assert_eq!(
        world.status().await,
        json!({
            "backup": {"state": "new"},
            "files": {"state": "good", "looked": 0},
            "jobs": {"state": "good"},
        })
    );
}

/// Every list and every read that takes no id, besides the status itself.
const OTHER_READS: [&str; 41] = [
    "/api",
    "/api/api_resources",
    "/api/assets",
    "/api/custom_vocabs",
    "/api/data_types",
    "/api/item_sets",
    "/api/items",
    "/api/jobs",
    "/api/me",
    "/api/media",
    "/api/modules",
    "/api/properties",
    "/api/resource_classes",
    "/api/resource_templates",
    "/api/resources",
    "/api/settings",
    "/api/settings/romeka_backup",
    "/api/settings?id=romeka_backup",
    "/api/site_pages",
    "/api/site_settings",
    "/api/site_settings/romeka_backup",
    "/api/sites",
    "/api/tags",
    "/api/users",
    "/api/user_settings",
    "/api/value_annotations",
    "/api/vocabularies",
    "/api/romeka/archive",
    "/api/romeka/bulk",
    "/api/romeka/dashboard",
    "/api/romeka/fields",
    "/api/romeka/fixity",
    "/api/romeka/imports",
    "/api/romeka/installation",
    "/api/romeka/items.csv",
    "/api/romeka/starters",
    "/api/romeka/time-zones",
    "/api/romeka/upload-limits",
    "/api/romeka/uploads",
    "/ready",
    "/s",
];

/// The reason of a failed backup can hold a path of the server.
#[tokio::test]
async fn no_other_route_answers_the_record_of_the_backups() {
    let world = world().await;
    let pool = world.pool.clone().into();
    record_backup(&pool, Some("cannot write /made-up/place"))
        .await
        .unwrap();
    assert!(world.status().await.to_string().contains("made-up"));

    let mut callers = vec![String::new(), world.admin.clone()];
    for role in ["researcher", "author", "reviewer", "editor", "global_admin"] {
        callers.push(caller(&world.pool, role).await.key);
    }
    for key in &callers {
        for path in OTHER_READS {
            let mark = if path.contains('?') { '&' } else { '?' };
            let read = request("GET", &format!("{path}{mark}{key}"));
            let answer = send(world.app.clone(), read).await;
            assert!(
                !answer.body.contains("made-up"),
                "{path} as {key}: {}",
                answer.body
            );
        }
        let uri = format!("/api/settings?{key}");
        let write = json_request("PATCH", &uri, r#"{"romeka_backup": {"failed": null}}"#);
        let answer = send(world.app.clone(), write).await;
        assert!(answer.status.is_client_error(), "{key}: {}", answer.status);
        assert!(!answer.body.contains("made-up"), "{}", answer.body);
    }
    assert_eq!(world.status().await["backup"]["state"], "failed");
    let last = callers.last().unwrap();
    let settings = request("GET", &format!("/api/settings?{last}"));
    let answer = send(world.app.clone(), settings).await;
    assert_eq!(answer.status, StatusCode::OK, "a global administrator");
}

/// The status and the record stay with the two administrator roles.
#[tokio::test]
async fn no_other_role_reads_or_changes_the_status() {
    let world = world().await;
    let mut callers = vec![String::new()];
    for role in ["researcher", "author", "reviewer", "editor"] {
        callers.push(caller(&world.pool, role).await.key);
    }
    for key in &callers {
        let read = request("GET", &format!("/api/romeka/status?{key}"));
        let answer = send(world.app.clone(), read).await;
        assert_eq!(answer.status, StatusCode::FORBIDDEN, "{key}");
        let uri = format!("/api/romeka/status/backup?{key}");
        let change = json_request("PUT", &uri, r#"{"elsewhere":true}"#);
        let answer = send(world.app.clone(), change).await;
        assert_eq!(answer.status, StatusCode::FORBIDDEN, "{key}");
    }
    assert_eq!(world.status().await["backup"], json!({"state": "new"}));
}

#[tokio::test]
async fn the_backup_is_known_from_its_own_record_or_from_the_word_of_an_administrator() {
    let world = world().await;
    world.add_original("one").await;
    world
        .age("UPDATE resource SET created = '2026-01-01 00:00:00'")
        .await;
    assert_eq!(world.status().await["backup"], json!({"state": "unknown"}));

    let pool = world.pool.clone().into();
    record_backup(&pool, None).await.unwrap();
    assert_eq!(world.status().await["backup"]["state"], "good");

    record_backup(&pool, Some("the disk is full"))
        .await
        .unwrap();
    let failed = world.status().await["backup"].clone();
    assert_eq!(failed["state"], "failed");
    assert_eq!(failed["why"], "the disk is full");

    record_backup(&pool, None).await.unwrap();
    world
        .age(
            "UPDATE setting SET value = json_set(value, '$.made', '2026-02-01T00:00:00Z')
             WHERE id = 'romeka_backup'",
        )
        .await;
    assert_eq!(
        world.status().await["backup"],
        json!({"state": "old", "made": "2026-02-01T00:00:00Z"})
    );

    let uri = format!("/api/romeka/status/backup?{}", world.admin);
    for (elsewhere, state) in [(true, "elsewhere"), (false, "old")] {
        let body = json!({"elsewhere": elsewhere}).to_string();
        let answer = send(world.app.clone(), json_request("PUT", &uri, &body)).await;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
        assert_eq!(answer.json()["backup"]["state"], state);
    }
}

#[tokio::test]
async fn files_that_are_not_in_the_store_are_said_until_they_are_back() {
    let world = world().await;
    for name in ["one", "two", "three"] {
        world.add_original(name).await;
        store_file(world.files.path(), name);
    }
    let original = world.files.path().join("original");
    let away = world.files.path().join("away");
    std::fs::rename(&original, &away).unwrap();
    assert_eq!(
        world.status().await["files"],
        json!({"state": "missing", "looked": 3, "missing": 3})
    );

    std::fs::rename(&away, &original).unwrap();
    let good = json!({"state": "good", "looked": 3});
    assert_eq!(world.status().await["files"], good);

    // A good look is kept, so a page load does not cost a look at the store.
    std::fs::rename(&original, &away).unwrap();
    assert_eq!(world.status().await["files"], good);
}

#[tokio::test]
async fn a_failed_job_is_said_until_one_of_its_kind_works_or_a_week_is_over() {
    let world = world().await;
    let failed = world.add_job(r"Romeka\Job\FixityCheck", "error").await;
    let jobs = world.status().await["jobs"].clone();
    assert_eq!(jobs["state"], "failed");
    assert_eq!(jobs["job"], failed.0);

    world.add_job(r"Romeka\Job\FixityCheck", "completed").await;
    assert_eq!(world.status().await["jobs"], json!({"state": "good"}));

    // An import says on its own screen how it ended.
    world
        .add_job(omeka_api::import::run::RUN_JOB, "error")
        .await;
    assert_eq!(world.status().await["jobs"], json!({"state": "good"}));

    world.add_job("Other", "error").await;
    assert_eq!(world.status().await["jobs"]["state"], "failed");
    world
        .age("UPDATE job SET ended = '2026-01-01 00:00:00' WHERE class = 'Other'")
        .await;
    assert_eq!(world.status().await["jobs"], json!({"state": "good"}));
}

/// The same reads and the same record on MySQL and MariaDB, when `ROMEKA_MYSQL_URL` names one.
#[tokio::test]
async fn the_status_reads_on_each_engine() {
    let (pool, _seed) = common::seeded_engine_pool().await;
    let app = common::router(pool.clone());

    record_backup(&pool, Some("made up")).await.unwrap();
    let answer = send(app.clone(), common::get("/api/romeka/status", true)).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    assert_eq!(answer.json()["backup"]["why"], "made up");
    assert_eq!(answer.json()["jobs"], json!({"state": "good"}));
    let failed = with_db!(&pool, |db| {
        let jobs = JobRepo::new(db);
        let mut last = None;
        for (class, status) in [("A", "error"), ("B", "error"), ("B", "completed")] {
            let job = jobs.create(&job(class)).await.unwrap().id;
            jobs.finish(job, status).await.unwrap();
            last = last.or(Some(job));
        }
        last.unwrap()
    });
    let answer = send(app.clone(), common::get("/api/romeka/status", true)).await;
    assert_eq!(answer.json()["jobs"]["job"], failed.0, "{}", answer.body);
    // The seeded media names an original that no store here holds.
    assert_eq!(answer.json()["files"]["state"], "missing");

    record_backup(&pool, None).await.unwrap();
    let answer = send(app, common::get("/api/romeka/status", true)).await;
    assert_eq!(answer.json()["backup"]["state"], "good");
}
