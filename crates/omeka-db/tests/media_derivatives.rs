//! `romeka_media_derivative`: one row per media and kind, claimed once, settled
//! once, and removed with its media.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use omeka_db::repos::{ItemRepo, JobRepo, MediaDerivativeRepo, MediaRepo};
use omeka_db::rows::{DerivativeKind, DerivativeState, NewDerivative, NewItem, NewJob, NewMedia};
use sqlx::SqlitePool;

async fn media(pool: &SqlitePool, storage_id: &str) -> omeka_db::ids::MediaId {
    let item = ItemRepo::new(pool)
        .create(&NewItem::default())
        .await
        .expect("item");
    MediaRepo::new(pool)
        .create(&NewMedia {
            item_id: item.id(),
            ingester: "upload".to_string(),
            renderer: "file".to_string(),
            storage_id: Some(storage_id.to_string()),
            extension: Some("mp4".to_string()),
            media_type: Some("video/mp4".to_string()),
            source: Some("reel.mp4".to_string()),
            has_original: true,
            ..NewMedia::default()
        })
        .await
        .expect("media")
        .id()
}

fn poster(id: omeka_db::ids::MediaId) -> NewDerivative {
    NewDerivative {
        media_id: id,
        kind: DerivativeKind::Poster,
    }
}

#[tokio::test]
async fn one_media_and_kind_has_one_row() {
    let pool = common::memory().await;
    let id = media(&pool, "queue-1").await;
    let repo = MediaDerivativeRepo::new(&pool);

    assert!(repo.enqueue(&poster(id)).await.unwrap());
    assert!(
        !repo.enqueue(&poster(id)).await.unwrap(),
        "a second queue of the same pair keeps the first row"
    );
    assert_eq!(repo.for_media(id).await.unwrap().len(), 1);
}

#[tokio::test]
async fn a_claim_takes_the_row_once_and_counts_the_attempt() {
    let pool = common::memory().await;
    let first = media(&pool, "queue-2").await;
    let second = media(&pool, "queue-3").await;
    let repo = MediaDerivativeRepo::new(&pool);
    repo.enqueue(&poster(second)).await.unwrap();
    repo.enqueue(&poster(first)).await.unwrap();
    assert_eq!(repo.pending(&["ffmpeg"]).await.unwrap(), 2);

    let claimed = repo.claim_next(&["ffmpeg"]).await.unwrap().expect("a row");
    assert_eq!(claimed.state, DerivativeState::Running);
    assert_eq!(claimed.attempts, 1);
    assert!(claimed.started.is_some());

    let next = repo
        .claim_next(&["ffmpeg"])
        .await
        .unwrap()
        .expect("the second row");
    assert_ne!(claimed.media_id, next.media_id, "one claim per row");
    assert_eq!(repo.pending(&["ffmpeg"]).await.unwrap(), 0);
    assert!(repo.claim_next(&["ffmpeg"]).await.unwrap().is_none());
}

#[tokio::test]
async fn an_access_copy_is_claimed_when_this_worker_runs_its_tool_and_left_otherwise() {
    let pool = common::memory().await;
    let video = media(&pool, "queue-access").await;
    let image = media(&pool, "queue-image").await;
    let document = media(&pool, "queue-document").await;
    let repo = MediaDerivativeRepo::new(&pool);
    for (id, tool) in [(image, "vips"), (video, "ffmpeg"), (document, "soffice")] {
        assert!(
            repo.plan(
                &NewDerivative {
                    media_id: id,
                    kind: DerivativeKind::AccessCopy,
                },
                DerivativeState::Pending,
                None,
                Some(tool),
            )
            .await
            .unwrap()
        );
    }
    let commands = ["ffmpeg", "soffice"];
    assert_eq!(
        repo.pending(&commands).await.unwrap(),
        2,
        "the copies whose commands this worker runs are its work"
    );
    let mut claimed = Vec::new();
    while let Some(row) = repo.claim_next(&commands).await.unwrap() {
        claimed.push(row.media_id);
    }
    assert_eq!(
        claimed.len(),
        2,
        "the ffmpeg and soffice copies are this worker's"
    );
    assert!(claimed.contains(&video) && claimed.contains(&document));
    let waiting = repo
        .get(image, DerivativeKind::AccessCopy)
        .await
        .unwrap()
        .expect("the row");
    assert_eq!(waiting.state, DerivativeState::Pending);

    // A preview row queued behind the copies is claimed next.
    repo.enqueue(&poster(video)).await.unwrap();
    assert_eq!(
        repo.pending(&["ffmpeg"]).await.unwrap(),
        1,
        "the poster is the only row this worker can still claim"
    );
    let next = repo
        .claim_next(&["ffmpeg"])
        .await
        .unwrap()
        .expect("the poster");
    assert_eq!(next.kind, DerivativeKind::Poster);

    // From the other side, a worker that has `vips` claims the image copy and
    // leaves the ffmpeg row alone. The two filters are disjoint.
    let claimed = repo
        .claim_next(&["exiftool", "vips"])
        .await
        .unwrap()
        .expect("the image copy");
    assert_eq!(claimed.media_id, image);
    assert!(
        repo.claim_next(&["exiftool", "vips"])
            .await
            .unwrap()
            .is_none()
    );
}

/// A copy settled `none` because this install lacked its command keeps the command when it is
/// retried, so the install that has it claims the row.
#[tokio::test]
async fn a_retried_access_copy_keeps_the_command_its_plan_named() {
    let pool = common::memory().await;
    let id = media(&pool, "queue-retry-master").await;
    let repo = MediaDerivativeRepo::new(&pool);
    repo.plan(
        &NewDerivative {
            media_id: id,
            kind: DerivativeKind::AccessCopy,
        },
        DerivativeState::None,
        Some("needs vips, not installed"),
        Some("vips"),
    )
    .await
    .unwrap();
    assert!(repo.retry(id, DerivativeKind::AccessCopy).await.unwrap());
    let row = repo
        .get(id, DerivativeKind::AccessCopy)
        .await
        .unwrap()
        .expect("the row");
    assert_eq!(row.state, DerivativeState::Pending);
    assert_eq!(row.tool.as_deref(), Some("vips"));
    assert!(row.reason.is_none());
    let claimed = repo
        .claim_next(&["vips"])
        .await
        .unwrap()
        .expect("the tools image claims it");
    assert_eq!(claimed.media_id, id);
}

#[tokio::test]
async fn a_running_row_goes_back_to_the_queue_and_is_claimed_again() {
    let pool = common::memory().await;
    let id = media(&pool, "queue-requeue").await;
    let repo = MediaDerivativeRepo::new(&pool);
    repo.enqueue(&poster(id)).await.unwrap();
    let claimed = repo.claim_next(&["ffmpeg"]).await.unwrap().expect("a row");
    assert_eq!(claimed.state, DerivativeState::Running);

    assert!(repo.requeue(id, DerivativeKind::Poster).await.unwrap());
    let queued = repo
        .get(id, DerivativeKind::Poster)
        .await
        .unwrap()
        .expect("the row");
    assert_eq!(queued.state, DerivativeState::Pending);
    assert!(queued.started.is_none());
    assert!(queued.progress.is_none());
    assert_eq!(queued.attempts, 1, "the attempt it made is still counted");

    let again = repo
        .claim_next(&["ffmpeg"])
        .await
        .unwrap()
        .expect("a second claim");
    assert_eq!(again.state, DerivativeState::Running);
    assert_eq!(again.attempts, 2);
}

#[tokio::test]
async fn a_planned_decision_is_settled_with_its_words() {
    let pool = common::memory().await;
    let id = media(&pool, "queue-original").await;
    let repo = MediaDerivativeRepo::new(&pool);
    assert!(
        repo.plan(
            &NewDerivative {
                media_id: id,
                kind: DerivativeKind::AccessCopy,
            },
            DerivativeState::None,
            Some("a browser shows the original"),
            None,
        )
        .await
        .unwrap()
    );
    let row = repo
        .get(id, DerivativeKind::AccessCopy)
        .await
        .unwrap()
        .expect("the row");
    assert_eq!(row.state, DerivativeState::None);
    assert_eq!(row.reason.as_deref(), Some("a browser shows the original"));
    assert!(row.finished.is_some(), "a settled row says when");
    assert_eq!(row.attempts, 0);
}

#[tokio::test]
async fn a_settled_row_keeps_its_reason_and_is_not_reclaimed() {
    let pool = common::memory().await;
    let id = media(&pool, "queue-4").await;
    let repo = MediaDerivativeRepo::new(&pool);
    repo.enqueue(&poster(id)).await.unwrap();
    let claimed = repo.claim_next(&["ffmpeg"]).await.unwrap().expect("a row");

    assert!(
        repo.finish(
            id,
            DerivativeKind::Poster,
            DerivativeState::Failed,
            Some("the ffmpeg command failed: exit status 1".to_string()),
            Some("ffmpeg".to_string()),
        )
        .await
        .unwrap()
    );
    let row = repo
        .get(id, DerivativeKind::Poster)
        .await
        .unwrap()
        .expect("row");
    assert_eq!(row.state, DerivativeState::Failed);
    assert_eq!(row.tool.as_deref(), Some("ffmpeg"));
    assert_eq!(
        row.reason.as_deref(),
        Some("the ffmpeg command failed: exit status 1")
    );
    assert!(row.finished.is_some());
    assert!(repo.claim_next(&["ffmpeg"]).await.unwrap().is_none());
    assert!(
        !repo
            .finish(
                id,
                DerivativeKind::Poster,
                DerivativeState::Ready,
                None,
                None
            )
            .await
            .unwrap(),
        "a settled row is not settled twice"
    );
    assert_eq!(claimed.media_id, id);
}

#[tokio::test]
async fn retry_reopens_failed_and_skipped_rows_only() {
    let pool = common::memory().await;
    let failed = media(&pool, "queue-5").await;
    let ready = media(&pool, "queue-6").await;
    let repo = MediaDerivativeRepo::new(&pool);
    for id in [failed, ready] {
        repo.enqueue(&poster(id)).await.unwrap();
        repo.claim_next(&["ffmpeg"])
            .await
            .unwrap()
            .expect("claimed");
    }
    repo.finish(
        failed,
        DerivativeKind::Poster,
        DerivativeState::Failed,
        Some("no".to_string()),
        None,
    )
    .await
    .unwrap();
    repo.finish(
        ready,
        DerivativeKind::Poster,
        DerivativeState::Ready,
        None,
        None,
    )
    .await
    .unwrap();

    assert!(repo.retry(failed, DerivativeKind::Poster).await.unwrap());
    assert!(!repo.retry(ready, DerivativeKind::Poster).await.unwrap());
    let row = repo
        .get(failed, DerivativeKind::Poster)
        .await
        .unwrap()
        .expect("row");
    assert_eq!(row.state, DerivativeState::Pending);
    assert!(row.reason.is_none());
    assert!(row.started.is_none());
}

/// The automatic retry gives up on a row that failed its last allowed attempt;
/// a person's retry still puts it back.
#[tokio::test]
async fn an_automatic_retry_stops_at_the_attempt_limit() {
    let pool = common::memory().await;
    let id = media(&pool, "queue-limit").await;
    let repo = MediaDerivativeRepo::new(&pool);
    repo.enqueue(&poster(id)).await.unwrap();
    let fail = || async {
        repo.claim_next(&["ffmpeg"])
            .await
            .unwrap()
            .expect("claimed");
        repo.finish(
            id,
            DerivativeKind::Poster,
            DerivativeState::Failed,
            Some("no".to_string()),
            None,
        )
        .await
        .unwrap();
    };

    fail().await;
    assert!(
        repo.retry_within(id, DerivativeKind::Poster, 2)
            .await
            .unwrap(),
        "one failure of two allowed"
    );
    fail().await;
    assert!(
        !repo
            .retry_within(id, DerivativeKind::Poster, 2)
            .await
            .unwrap(),
        "two failures of two allowed"
    );
    let row = repo
        .get(id, DerivativeKind::Poster)
        .await
        .unwrap()
        .expect("row");
    assert_eq!(row.state, DerivativeState::Failed, "the row stays failed");
    assert_eq!(row.reason.as_deref(), Some("no"));

    assert!(
        repo.retry(id, DerivativeKind::Poster).await.unwrap(),
        "a retry by hand has no limit"
    );
}

#[tokio::test]
async fn deleting_the_media_removes_its_rows() {
    let pool = common::memory().await;
    let id = media(&pool, "queue-7").await;
    let repo = MediaDerivativeRepo::new(&pool);
    repo.enqueue(&poster(id)).await.unwrap();
    MediaRepo::new(&pool)
        .delete(id)
        .await
        .expect("delete media");
    assert!(repo.for_media(id).await.unwrap().is_empty());
}

#[test]
fn every_kind_and_state_round_trips_its_name() {
    for kind in DerivativeKind::ALL {
        assert_eq!(DerivativeKind::parse(kind.name()), Some(kind));
    }
    for state in DerivativeState::ALL {
        assert_eq!(DerivativeState::parse(state.name()).unwrap(), state);
    }
    assert_eq!(
        DerivativeKind::parse("poster"),
        Some(DerivativeKind::Poster)
    );
    assert!(DerivativeState::parse("making").is_err());
}

#[tokio::test]
async fn a_worker_of_this_class_is_active_until_it_ends() {
    let pool = common::memory().await;
    let repo = JobRepo::new(&pool);
    assert!(!repo.active_of_class(omeka_api_class()).await.unwrap());
    let job = repo
        .create(&NewJob {
            owner_id: None,
            pid: None,
            status: Some("starting".to_string()),
            class: omeka_api_class().to_string(),
            args: Some(serde_json::json!({})),
            log: None,
            started: None,
        })
        .await
        .unwrap();
    assert!(repo.active_of_class(omeka_api_class()).await.unwrap());
    repo.finish(job.id, "completed").await.unwrap();
    assert!(!repo.active_of_class(omeka_api_class()).await.unwrap());
}

#[tokio::test]
async fn a_worker_ends_only_when_no_row_it_can_claim_waits() {
    let pool = common::memory().await;
    let id = media(&pool, "queue-end").await;
    let repo = MediaDerivativeRepo::new(&pool);
    let jobs = JobRepo::new(&pool);
    let job = jobs
        .create(&NewJob {
            owner_id: None,
            pid: None,
            status: Some("starting".to_string()),
            class: omeka_api_class().to_string(),
            args: Some(serde_json::json!({})),
            log: None,
            started: None,
        })
        .await
        .unwrap()
        .id;
    jobs.start(job, "1").await.unwrap();

    repo.enqueue(&poster(id)).await.unwrap();
    assert!(!repo.end_worker(job, &["ffmpeg"]).await.unwrap());
    assert!(jobs.active_of_class(omeka_api_class()).await.unwrap());

    // Claimed, so nothing waits; a copy for a tool this worker lacks is not its work.
    repo.claim_next(&["ffmpeg"]).await.unwrap().expect("a row");
    let copy = NewDerivative {
        media_id: id,
        kind: DerivativeKind::AccessCopy,
    };
    repo.plan(&copy, DerivativeState::Pending, None, Some("vips"))
        .await
        .unwrap();
    assert!(!repo.end_worker(job, &["ffmpeg", "vips"]).await.unwrap());

    // A stop request is the runner's to answer, whatever the queue holds.
    assert!(jobs.request_stop(job).await.unwrap());
    assert!(!repo.end_worker(job, &["ffmpeg"]).await.unwrap());
    jobs.set_status(job, "in_progress").await.unwrap();

    assert!(repo.end_worker(job, &["ffmpeg"]).await.unwrap());
    let row = jobs.get(job).await.unwrap().expect("the job");
    assert_eq!(row.status.as_deref(), Some("completed"));
    assert!(row.ended.is_some());
    assert!(!repo.end_worker(job, &["ffmpeg"]).await.unwrap(), "once");
}

/// The class string a worker row carries: the one
/// `omeka_api::derivatives::DERIVATIVES_JOB` holds, written here because
/// `omeka-db` does not depend on `omeka-api`.
fn omeka_api_class() -> &'static str {
    "Romeka\\Job\\MediaDerivatives"
}
