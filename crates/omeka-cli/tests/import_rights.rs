//! An import job acts with the rights its person has now: it stops when that person may no longer
//! import, what it did before can be undone, and it goes on when the right is back. A job an
//! operator starts from the command line has no person and needs none.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod import_site;

use std::sync::Arc;
use std::time::Duration;

use import_site::{Site, jpeg, site};
use omeka_api::import::archive::ArchiveRoots;
use omeka_api::import::undo::UNDO_JOB;
use omeka_cli::jobs::compose_job;
use omeka_db::ids::{ImportId, UserId};
use omeka_db::repos::{ImportRepo, JobRepo, UserRepo};
use omeka_db::rows::{ImportRow, ImportStatus, JobRow, NewUser};
use omeka_server::{JobDispatch, ResumeEnv, resume_imports};
use serde_json::{Value, json};

const PATTERN: &str = r"^(?<identifier>A_\d{3})\.jpg$";
const ITEMS: usize = 6;
/// The records done when a change made after the first item (two records, it and its media) stops
/// the run: the item in hand is finished, and no other begins.
const STOPPED_AT: usize = 4;

const NOT_ADMIN: &str = "the person who started it is no longer an administrator";
const INACTIVE: &str = "the account of the person who started it is no longer active";
const GONE: &str = "the account of the person who started it no longer exists";

/// A site with a second account of `role`, which the job acts for.
async fn site_and(role: &str) -> (Site, UserId) {
    let site = site().await;
    let jpeg = jpeg();
    for n in 0..ITEMS {
        site.write_object(&format!("A_{n:03}.jpg"), &jpeg);
    }
    let person = UserRepo::new(&site.pool)
        .create(&NewUser {
            email: "person@example.org".into(),
            name: "Person".into(),
            password_hash: None,
            role: role.into(),
            is_active: true,
            created: None,
        })
        .await
        .unwrap();
    // The jobs below belong to this account, whosever session asked for them.
    execute(
        &site,
        &format!(
            "CREATE TRIGGER belongs AFTER INSERT ON job BEGIN
               UPDATE job SET owner_id = {} WHERE id = NEW.id; END",
            person.id.0
        ),
    )
    .await;
    (site, person.id)
}

async fn execute(site: &Site, sql: &str) {
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
        .execute(&site.pool)
        .await
        .unwrap();
}

/// Apply `change` to the accounts as soon as the job in work has dealt with two records.
async fn after_two(site: &Site, member: &str, change: &str) {
    execute(
        site,
        &format!(
            "CREATE TRIGGER changes AFTER UPDATE OF summary ON romeka_import
             WHEN NEW.status IN ('running', 'undoing')
              AND json_extract(NEW.summary, '$.{member}.done') >= 2
             BEGIN {change}; END"
        ),
    )
    .await;
}

async fn draft(site: &Site) -> u64 {
    site.draft(|plan| plan["grouping"]["pattern"] = json!(PATTERN))
        .await
}

fn done(row: &ImportRow) -> Value {
    row.summary.clone().unwrap_or(Value::Null)["progress"]["done"].clone()
}

/// Wait until every job wrote its ending.
async fn settled(site: &Site) {
    let tasks = std::mem::take(&mut *site.jobs.tasks.lock().unwrap());
    for task in tasks {
        task.await.unwrap();
    }
}

/// The job of `row` once its runner wrote its ending.
async fn job(site: &Site, row: &ImportRow) -> JobRow {
    settled(site).await;
    JobRepo::new(&site.pool)
        .get(row.job_id.unwrap())
        .await
        .unwrap()
        .unwrap()
}

/// The import and its job say that the job stopped, and why.
async fn assert_stopped(site: &Site, row: &ImportRow, reason: &str) {
    assert_eq!(row.status, ImportStatus::RunFailed, "{reason}");
    let job = job(site, row).await;
    assert_eq!(job.status.as_deref(), Some("error"), "{reason}");
    let log = job.log.unwrap_or_default();
    assert!(log.contains(reason), "{reason}: {log}");
}

async fn undo(site: &Site, id: u64) -> ImportRow {
    let asked = site
        .send("POST", &format!("/api/romeka/imports/{id}/undo"), None)
        .await;
    assert_eq!(asked.status, 200, "{}", asked.body);
    undone(site, id).await
}

async fn undone(site: &Site, id: u64) -> ImportRow {
    settled(site).await;
    site.row(id).await
}

/// Import as `role`, make `change` after two records, and answer the site and the import.
async fn stops(role: &str, change: &str, reason: &str) -> (Site, u64) {
    let (site, person) = site_and(role).await;
    let id = draft(&site).await;
    let change = change.replace("{person}", &person.0.to_string());
    after_two(&site, "progress", &change).await;

    let row = site.run(id).await;

    assert_eq!(done(&row), STOPPED_AT, "{role}, {change}");
    assert_stopped(&site, &row, reason).await;
    (site, id)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_stops_when_its_person_is_no_longer_an_administrator() {
    for (role, now) in [
        ("global_admin", "editor"),
        ("site_admin", "editor"),
        ("site_admin", "reviewer"),
        ("site_admin", "author"),
        ("global_admin", "researcher"),
    ] {
        let change = format!("UPDATE user SET role = '{now}' WHERE id = {{person}}");
        let (site, _) = stops(role, &change, NOT_ADMIN).await;
        assert_eq!(site.items().await.len(), 2, "{role} to {now}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_stops_when_the_account_of_its_person_is_deactivated_or_deleted() {
    stops(
        "global_admin",
        "UPDATE user SET is_active = 0 WHERE id = {person}",
        INACTIVE,
    )
    .await;
    stops("site_admin", "DELETE FROM user WHERE id = {person}", GONE).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_a_stopped_run_wrote_can_be_undone() {
    let (site, id) = stops(
        "global_admin",
        "UPDATE user SET role = 'editor' WHERE id = {person}",
        NOT_ADMIN,
    )
    .await;
    assert!(!site.items().await.is_empty());
    execute(&site, "DROP TRIGGER belongs").await;

    let row = undo(&site, id).await;

    assert_eq!(row.status, ImportStatus::Undone, "{:?}", row.summary);
    assert!(site.items().await.is_empty());
    assert!(site.media().await.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_of_an_administrator_goes_on() {
    for (role, now) in [
        ("global_admin", "global_admin"),
        ("site_admin", "site_admin"),
        ("global_admin", "site_admin"),
        ("site_admin", "global_admin"),
    ] {
        let (site, person) = site_and(role).await;
        let id = draft(&site).await;
        let change = format!("UPDATE user SET role = '{now}' WHERE id = {}", person.0);
        after_two(&site, "progress", &change).await;

        let row = site.run(id).await;

        assert_eq!(row.status, ImportStatus::Done, "{role} to {now}");
        assert_eq!(site.items().await.len(), ITEMS, "{role} to {now}");
        assert_eq!(job(&site, &row).await.status.as_deref(), Some("completed"));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_retry_after_the_right_came_back_writes_the_rest_once() {
    let (site, id) = stops(
        "site_admin",
        "UPDATE user SET role = 'editor' WHERE id = {person}",
        NOT_ADMIN,
    )
    .await;

    let refused = site.run(id).await;
    assert_stopped(&site, &refused, NOT_ADMIN).await;
    assert_eq!(done(&refused), STOPPED_AT, "the retry wrote nothing");

    execute(
        &site,
        "DROP TRIGGER changes; UPDATE user SET role = 'site_admin'
         WHERE email = 'person@example.org'",
    )
    .await;
    let row = site.run(id).await;

    assert_eq!(row.status, ImportStatus::Done, "{:?}", row.summary);
    assert_eq!(site.items().await.len(), ITEMS);
    assert_eq!(site.media().await.len(), ITEMS);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_paused_run_goes_on_only_with_the_right() {
    let (site, person) = site_and("global_admin").await;
    let id = draft(&site).await;
    after_two(
        &site,
        "progress",
        "UPDATE romeka_import SET stop_requested = 1 WHERE id = NEW.id",
    )
    .await;
    let paused = site.run(id).await;
    assert_eq!(paused.summary.as_ref().unwrap()["stopped"], true);
    let written = site.items().await.len();
    execute(&site, "DROP TRIGGER changes").await;

    let role = |role: &str| format!("UPDATE user SET role = '{role}' WHERE id = {}", person.0);
    execute(&site, &role("editor")).await;
    let refused = site.run(id).await;
    assert_stopped(&site, &refused, NOT_ADMIN).await;
    assert_eq!(site.items().await.len(), written);

    execute(&site, &role("global_admin")).await;
    let row = site.run(id).await;
    assert_eq!(row.status, ImportStatus::Done, "{:?}", row.summary);
    assert_eq!(site.items().await.len(), ITEMS);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_the_server_resumes_acts_with_the_rights_of_now() {
    for (change, reason) in [
        (
            "UPDATE user SET role = 'editor' WHERE id = {person}",
            NOT_ADMIN,
        ),
        ("DELETE FROM user WHERE id = {person}", GONE),
    ] {
        let (site, person) = site_and("global_admin").await;
        let id = draft(&site).await;
        after_two(
            &site,
            "progress",
            "UPDATE romeka_import SET stop_requested = 1 WHERE id = NEW.id",
        )
        .await;
        site.run(id).await;
        let written = site.items().await.len();
        // As a restart leaves it: interrupted, not stopped by a person.
        execute(
            &site,
            &format!(
                "DROP TRIGGER changes; DROP TRIGGER belongs;
                 UPDATE romeka_import SET stop_requested = 0, summary =
                   json_set(summary, '$.stopped', json('false'), '$.interrupted', '2026-01-01 00:00:00');
                 {}",
                change.replace("{person}", &person.0.to_string())
            ),
        )
        .await;
        let env = ResumeEnv {
            jobs: Arc::clone(&site.jobs) as Arc<dyn JobDispatch>,
            store: site.store.clone(),
            roots: ArchiveRoots::new([("archive".to_string(), site.archive.clone())]).unwrap(),
        };

        resume_imports(&site.pool.clone().into(), &env, Duration::from_millis(10)).await;

        let row = site.ended(id).await;
        assert_stopped(&site, &row, reason).await;
        assert_eq!(site.items().await.len(), written, "{reason}");
        // An administrator who presses Try again finishes it under their own name.
        let row = site.run(id).await;
        assert_eq!(row.status, ImportStatus::Done, "{:?}", row.summary);
        assert_eq!(site.items().await.len(), ITEMS);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_undo_stops_when_its_person_may_no_longer_import() {
    for (change, reason) in [
        (
            "UPDATE user SET role = 'editor' WHERE id = {person}",
            NOT_ADMIN,
        ),
        (
            "UPDATE user SET is_active = 0 WHERE id = {person}",
            INACTIVE,
        ),
        ("DELETE FROM user WHERE id = {person}", GONE),
    ] {
        let (site, person) = site_and("site_admin").await;
        let id = draft(&site).await;
        assert_eq!(site.run(id).await.status, ImportStatus::Done);
        let ledger = site.ledger(id).await.len();
        let change = change.replace("{person}", &person.0.to_string());
        after_two(&site, "undo.progress", &change).await;

        let row = undo(&site, id).await;

        assert_eq!(row.status, ImportStatus::UndoFailed, "{reason}");
        assert_eq!(site.ledger(id).await.len(), ledger - 2, "{reason}");
        let log = job(&site, &row).await.log.unwrap_or_default();
        assert!(log.contains(reason), "{reason}: {log}");

        execute(&site, "DROP TRIGGER changes; DROP TRIGGER belongs").await;
        assert_eq!(undo(&site, id).await.status, ImportStatus::Undone);
        assert!(site.items().await.is_empty());
    }
}

/// The two undo jobs with no owner: one whose person is gone, and an operator's.
#[tokio::test(flavor = "multi_thread")]
async fn a_job_with_no_person_works_only_for_an_operator() {
    let (site, _) = site_and("global_admin").await;
    let id = draft(&site).await;
    assert_eq!(site.run(id).await.status, ImportStatus::Done);
    execute(&site, "DROP TRIGGER belongs").await;
    let imports = ImportRepo::new(&site.pool);
    for (args, ending) in [
        (json!({ "importId": id }), ImportStatus::UndoFailed),
        (
            json!({ "importId": id, "operator": true }),
            ImportStatus::Undone,
        ),
    ] {
        imports.start_undo(ImportId(id)).await.unwrap();
        let job = compose_job(&site.pool.clone().into(), UNDO_JOB, &args, None)
            .await
            .unwrap();
        imports.set_job(ImportId(id), job).await.unwrap();
        site.jobs.start(job).unwrap();
        assert_eq!(undone(&site, id).await.status, ending, "{args}");
    }
    assert!(site.items().await.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn an_import_that_deletes_stops_too() {
    let (site, person) = site_and("site_admin").await;
    let made = draft(&site).await;
    assert_eq!(site.run(made).await.status, ImportStatus::Done);
    let id = site
        .draft(|plan| {
            plan["grouping"]["pattern"] = json!(PATTERN);
            plan["action"]["action"] = json!("delete");
            plan["action"]["match"]["item"]["scope"] = json!("all");
        })
        .await;
    let change = format!("UPDATE user SET role = 'editor' WHERE id = {}", person.0);
    after_two(&site, "progress", &change).await;
    let check = site.check(id).await;
    assert_eq!(check["deletes"], ITEMS, "{check}");

    let started = site
        .send(
            "POST",
            &format!("/api/romeka/imports/{id}/run"),
            Some(json!({ "digest": check["digest"], "confirm": ITEMS })),
        )
        .await;
    assert_eq!(started.status, 200, "{}", started.body);
    let row = site.ended(id).await;

    assert_stopped(&site, &row, NOT_ADMIN).await;
    assert_eq!(
        site.items().await.len(),
        ITEMS - 3,
        "two before the change, one in hand"
    );
}

/// A reader that finds the job dead ends its import. A job that was only slow sees that after the
/// record in hand, and leaves the import as the reader left it.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_stops_when_its_import_was_ended_beside_it() {
    let (site, _) = site_and("global_admin").await;
    after_two(
        &site,
        "progress",
        "UPDATE romeka_import SET status = 'run_failed' WHERE id = NEW.id",
    )
    .await;
    let id = draft(&site).await;
    let row = site.run(id).await;
    let log = job(&site, &row).await.log.unwrap_or_default();

    assert_eq!(row.status, ImportStatus::RunFailed);
    assert!(log.contains("no longer run by this job"), "{log}");
    assert_eq!(site.items().await.len(), STOPPED_AT / 2);
    assert_eq!(done(&site.row(id).await), json!(2), "it stores no more");
}
