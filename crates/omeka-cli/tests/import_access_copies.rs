//! An import's media get the same playable-copy decision an API create gets
//! (`omeka_api::derivatives::enqueue_access`): one `access_copy` row for each
//! created audio, video or stored image, none for a PDF. The decision never
//! fails the run, a retry decides nothing twice, and an undo leaves no row.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::import_site;

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use import_site::{GateHandle, Site, site};
use omeka_db::ids::{ImportId, JobId, MediaId};
use omeka_db::repos::{JobRepo, MediaDerivativeRepo};
use omeka_db::rows::{DerivativeKind, DerivativeRow, DerivativeState, ImportStatus, MediaRow};
use omeka_media::store::Store;
use serde_json::json;

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/media-kinds")
            .join(name),
    )
    .unwrap()
}

/// One video, one image and one PDF, each its own item.
fn three_kinds(site: &Site) {
    site.write_object("reel.mkv", &fixture("video.mkv"));
    site.write_object("photo.jpg", &fixture("image.jpg"));
    site.write_object("letter.pdf", &fixture("doc.pdf"));
}

/// Start the run and wait for its job, not only its import, to end.
async fn run_to_the_end(site: &Site, id: u64) -> (ImportStatus, String) {
    let job = JobId::from(site.start(id).await);
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let row = JobRepo::new(&site.pool).get(job).await.unwrap().unwrap();
        if matches!(
            row.status.as_deref(),
            Some("completed" | "error" | "stopped")
        ) {
            assert_eq!(row.status.as_deref(), Some("completed"), "{:?}", row.log);
            return (site.row(id).await.status, row.log.unwrap_or_default());
        }
        assert!(Instant::now() < deadline, "job {} did not end", job.0);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn media_typed(site: &Site, prefix: &str) -> MediaRow {
    site.media()
        .await
        .into_iter()
        .find(|media| {
            media
                .media_type
                .as_deref()
                .is_some_and(|t| t.starts_with(prefix))
        })
        .unwrap_or_else(|| panic!("no {prefix} media"))
}

async fn access_row(site: &Site, media: MediaId) -> Option<DerivativeRow> {
    MediaDerivativeRepo::new(&site.pool)
        .for_media(media)
        .await
        .unwrap()
        .into_iter()
        .find(|row| row.kind == DerivativeKind::AccessCopy)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_records_a_playable_copy_decision_for_its_video_and_image_only() {
    let site = site().await;
    three_kinds(&site);
    let id = site.draft(|_| {}).await;

    let (status, _) = run_to_the_end(&site, id).await;

    assert_eq!(status, ImportStatus::Done);
    for prefix in ["video/", "image/"] {
        let media = media_typed(&site, prefix).await;
        let row = access_row(&site, media.id())
            .await
            .unwrap_or_else(|| panic!("the {prefix} media has an access_copy row"));
        match row.state {
            DerivativeState::Pending => assert!(row.tool.is_some(), "{row:?}"),
            DerivativeState::None => assert!(row.reason.is_some(), "{row:?}"),
            other => panic!("{prefix} access_copy is {other:?}"),
        }
    }
    let pdf = media_typed(&site, "application/pdf").await;
    assert!(
        access_row(&site, pdf.id()).await.is_none(),
        "a PDF gets no access_copy row"
    );
}

/// Nothing goes on with an import that is done, so a process that ends at any moment before leaves the
/// decisions to the run that does.
#[tokio::test(flavor = "multi_thread")]
async fn an_import_is_done_only_when_its_video_and_image_are_decided() {
    let site = site().await;
    three_kinds(&site);
    let id = site.draft(|_| {}).await;
    sqlx::query(
        "CREATE TRIGGER undecided BEFORE UPDATE ON romeka_import
         WHEN NEW.status = 'done' AND (SELECT COUNT(*) FROM romeka_media_derivative
                                       WHERE kind = 'access_copy') < 2
         BEGIN SELECT RAISE(ABORT, 'a media is not decided'); END",
    )
    .execute(&site.pool)
    .await
    .unwrap();

    let (status, _) = run_to_the_end(&site, id).await;

    assert_eq!(status, ImportStatus::Done);
}

/// An import whose records are all written and that is held at the first read of its film.
async fn held_at_its_film(site: &Site) -> (u64, JobId, GateHandle) {
    three_kinds(site);
    let id = site.draft(|_| {}).await;
    let gate = site.store.hold_read(".mkv");
    let job = JobId::from(site.start(id).await);
    let gate = tokio::task::spawn_blocking(move || {
        let reached = gate.reached.recv_timeout(Duration::from_secs(60));
        reached.expect("the run looks at its film");
        gate
    });
    let gate = gate.await.unwrap();
    assert_eq!(site.items().await.len(), 3);
    (id, job, gate)
}

/// How many media of the site have their decision.
async fn decided(site: &Site) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM romeka_media_derivative WHERE kind = 'access_copy'")
        .fetch_one(&site.pool)
        .await
        .unwrap()
}

async fn heartbeat(site: &Site, id: u64) -> String {
    let summary = site.row(id).await.summary.unwrap_or_default();
    summary["heartbeat"].as_str().unwrap_or_default().into()
}

/// A run counts as dead two minutes after its last heartbeat. A film can take longer than that.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_that_looks_at_a_film_is_alive_and_the_only_one() {
    let site = site().await;
    let (id, job, gate) = held_at_its_film(&site).await;
    let other = site.draft(|_| {}).await;
    let old = "2000-01-01 00:00:00";
    sqlx::query("UPDATE romeka_import SET summary = json_set(summary, '$.heartbeat', ?)")
        .bind(old)
        .execute(&site.pool)
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    while heartbeat(&site, id).await == old {
        assert!(Instant::now() < deadline, "the run is silent");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Each of these reads ends the runs that are dead.
    let shown = site
        .send("GET", &format!("/api/romeka/imports/{id}"), None)
        .await
        .json();
    assert_eq!(shown["status"], "running", "{shown}");
    for import in [id, other] {
        let digest = json!({ "digest": site.check(import).await["digest"] });
        let run = format!("/api/romeka/imports/{import}/run");
        let second = site.send("POST", &run, Some(digest)).await;
        assert_eq!(second.status, 409, "{}", second.body);
    }

    drop(gate);
    assert_eq!(site.ended(id).await.status, ImportStatus::Done);
    assert_eq!(site.row(id).await.job_id, Some(job));
    assert_eq!(decided(&site).await, 2);
}

/// Stop ends the import while the film is still held. Its media are there, so the job goes on to
/// decide about them, as after each stop.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_is_read_while_the_run_looks_at_a_film() {
    let site = site().await;
    let (id, _, gate) = held_at_its_film(&site).await;
    assert_eq!(decided(&site).await, 1, "the picture is decided");

    let stop = format!("/api/romeka/imports/{id}/stop");
    assert_eq!(site.send("POST", &stop, None).await.status, 202);
    let ended = site.ended(id).await;

    let summary = ended.summary.unwrap_or_default();
    assert_eq!(ended.status, ImportStatus::RunFailed, "{summary}");
    assert_eq!(summary["stopped"], true, "{summary}");
    assert_eq!(decided(&site).await, 1, "what was decided stays");
    drop(gate);
    site.jobs_ended().await;
    assert_eq!(decided(&site).await, 2);
    assert_eq!(site.items().await.len(), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_pass_over_a_done_import_decides_nothing() {
    let site = site().await;
    three_kinds(&site);
    let id = site.draft(|_| {}).await;
    run_to_the_end(&site, id).await;
    let store: Arc<dyn Store> = site.store.clone();
    let pool = omeka_db::DbPool::from(site.pool.clone());

    let again = omeka_api::import::access_copies::queue(&pool, &store, ImportId(id))
        .await
        .unwrap();

    assert_eq!(again.decided, 0, "each media was decided once");
    assert!(again.failures.is_empty(), "{:?}", again.failures);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_whose_decisions_fail_still_ends_done_and_logs_each() {
    let site = site().await;
    three_kinds(&site);
    let id = site.draft(|_| {}).await;
    sqlx::query("ALTER TABLE romeka_media_derivative RENAME TO romeka_media_derivative_gone")
        .execute(&site.pool)
        .await
        .unwrap();

    let (status, log) = run_to_the_end(&site, id).await;

    assert_eq!(status, ImportStatus::Done);
    assert_eq!(site.media().await.len(), 3);
    assert!(log.contains("playable cop"), "{log}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_undone_run_leaves_no_access_copy_row() {
    let site = site().await;
    three_kinds(&site);
    let id = site.draft(|_| {}).await;
    run_to_the_end(&site, id).await;
    let media: Vec<MediaId> = site.media().await.iter().map(MediaRow::id).collect();
    assert!(
        !MediaDerivativeRepo::new(&site.pool)
            .for_media_ids(&media)
            .await
            .unwrap()
            .is_empty()
    );

    let started = site
        .send("POST", &format!("/api/romeka/imports/{id}/undo"), None)
        .await;
    assert_eq!(started.status, 200, "{}", started.body);
    let deadline = Instant::now() + Duration::from_secs(60);
    while site.row(id).await.status == ImportStatus::Undoing {
        assert!(Instant::now() < deadline, "import {id} stayed undoing");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    assert_eq!(site.row(id).await.status, ImportStatus::Undone);
    assert!(site.media().await.is_empty());
    assert!(
        MediaDerivativeRepo::new(&site.pool)
            .for_media_ids(&media)
            .await
            .unwrap()
            .is_empty(),
        "the cascade removed every derivative row"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_video_queued_for_ffmpeg_gives_the_worker_a_job() {
    let site = site().await;
    three_kinds(&site);
    let id = site.draft(|_| {}).await;
    run_to_the_end(&site, id).await;
    let video = media_typed(&site, "video/").await;
    let row = access_row(&site, video.id()).await.unwrap();
    if row.state != DerivativeState::Pending {
        // No ffmpeg on this machine: the decision is none, with its reason.
        assert!(row.reason.is_some(), "{row:?}");
        return;
    }
    assert_eq!(row.tool.as_deref(), Some("ffmpeg"), "{row:?}");

    let pool = omeka_db::DbPool::from(site.pool.clone());
    let job = omeka_api::derivatives::queue_worker(&pool, None)
        .await
        .unwrap();

    assert!(
        job.is_some(),
        "the worker claims a pending ffmpeg access_copy row"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_picture_the_run_could_not_read_waits_for_the_worker_that_says_why() {
    let site = site().await;
    site.write_object("photo.jpg", &fixture("image.jpg"));
    site.write_object("torn.jpg", &fixture("image.jpg")[..200]);
    let id = site.draft(|_| {}).await;

    run_to_the_end(&site, id).await;

    let media = site.media().await;
    assert_eq!(media.len(), 2);
    for row in media {
        let previews: Vec<DerivativeKind> = MediaDerivativeRepo::new(&site.pool)
            .for_media(row.id())
            .await
            .unwrap()
            .into_iter()
            .map(|derivative| derivative.kind)
            .filter(|kind| *kind != DerivativeKind::AccessCopy)
            .collect();
        let expected: &[DerivativeKind] = if row.has_thumbnails {
            &[]
        } else {
            &[DerivativeKind::Thumbnail]
        };
        assert_eq!(previews, expected, "{:?}", row.source);
    }
    assert_eq!(
        site.media()
            .await
            .iter()
            .filter(|row| row.has_thumbnails)
            .count(),
        1
    );
}
