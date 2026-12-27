//! `romeka media derivatives --waiting`, the look the office worker takes each minute.

#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::import_site;

use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use import_site::{Site, jpeg, site};
use omeka_api::dead_jobs::worker_lock;
use omeka_api::derivatives::DERIVATIVES_JOB;
use omeka_cli::CliError;
use omeka_cli::commands::derivatives::run_waiting_with;
use omeka_db::ids::MediaId;
use omeka_db::repos::{ItemRepo, JobRepo, MediaDerivativeRepo, MediaRepo};
use omeka_db::rows::{
    DerivativeKind, DerivativeRow, DerivativeState, NewDerivative, NewItem, NewMedia,
};
use omeka_db::{Location, LockAttempt};
use omeka_media::store::{FileStore, Store};

/// A stored file with its access copy row. `ffmpeg` makes a film of one frame from it.
async fn media(site: &Site, name: &str, state: DerivativeState, tool: &str) -> MediaId {
    let item = ItemRepo::new(&site.pool)
        .create(&NewItem::default())
        .await
        .unwrap()
        .id();
    let original = site.files.join(format!("original/{name}.avi"));
    std::fs::create_dir_all(original.parent().unwrap()).unwrap();
    std::fs::write(original, jpeg()).unwrap();
    let media_id = MediaRepo::new(&site.pool)
        .create(&NewMedia {
            item_id: item,
            ingester: "upload".to_string(),
            renderer: "file".to_string(),
            media_type: Some("video/x-msvideo".to_string()),
            storage_id: Some(name.to_string()),
            extension: Some("avi".to_string()),
            has_original: true,
            ..NewMedia::default()
        })
        .await
        .unwrap()
        .id();
    let kind = DerivativeKind::AccessCopy;
    MediaDerivativeRepo::new(&site.pool)
        .plan(&NewDerivative { media_id, kind }, state, None, Some(tool))
        .await
        .unwrap();
    media_id
}

async fn row(site: &Site, media: MediaId) -> DerivativeRow {
    MediaDerivativeRepo::new(&site.pool)
        .get(media, DerivativeKind::AccessCopy)
        .await
        .unwrap()
        .unwrap()
}

fn database(site: &Site) -> Location {
    site.dir.path().join("romeka.db").into()
}

async fn look(site: &Site) -> Option<String> {
    let files = site.files.clone();
    let open = || Ok(Arc::new(FileStore::new(files, "/files")) as Arc<dyn Store>);
    run_waiting_with(&database(site), open).await.unwrap()
}

/// A look that must end before it opens the store.
async fn idle_look(site: &Site) {
    let database = database(site);
    let look = run_waiting_with(&database, || Err(CliError::message("the store was opened")));
    let log = tokio::time::timeout(Duration::from_secs(3), look)
        .await
        .expect("the look waits for no lock");
    assert_eq!(log.unwrap(), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_look_with_nothing_to_do_takes_no_lock_and_opens_no_store() {
    let site = site().await;
    let no_tool = media(&site, "no-tool", DerivativeState::None, "not-a-command").await;
    let failed = media(&site, "failed", DerivativeState::Failed, "ffmpeg").await;
    let before = [row(&site, no_tool).await, row(&site, failed).await];

    let writer = site.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
    idle_look(&site).await;
    drop(writer);

    assert_eq!(
        [row(&site, no_tool).await, row(&site, failed).await],
        before
    );
    let lock = site.dir.path().join("romeka.db-derivatives.lock");
    assert!(!lock.exists(), "nor the lock of the worker");

    let command = Command::new(env!("CARGO_BIN_EXE_romeka"))
        .args(["media", "derivatives", "--waiting", "--database"])
        .arg(site.dir.path().join("romeka.db"))
        .output()
        .unwrap();
    assert!(command.status.success(), "{command:?}");
    assert!(
        command.stdout.is_empty() && command.stderr.is_empty(),
        "{command:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_look_makes_what_waits_and_leaves_a_failed_copy() {
    let site = site().await;
    let failed = media(&site, "failed", DerivativeState::Failed, "ffmpeg").await;
    // As the server settles a copy whose tool only the other image has.
    let lacked = media(&site, "lacked", DerivativeState::None, "ffmpeg").await;
    let kept = row(&site, failed).await;

    let log = look(&site).await.expect("a job ran");

    assert!(log.contains("1 ready"), "{log}");
    let ran = row(&site, lacked).await;
    assert_eq!((ran.state, ran.attempts), (DerivativeState::Ready, 1));
    assert_eq!(row(&site, failed).await, kept);
    idle_look(&site).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_look_takes_back_the_file_of_a_dead_worker_and_not_of_a_live_one() {
    let site = site().await;
    let film = media(&site, "film", DerivativeState::Pending, "ffmpeg").await;
    let lacked = media(&site, "lacked", DerivativeState::None, "ffmpeg").await;
    let repo = MediaDerivativeRepo::new(&site.pool);
    repo.claim_next(&["ffmpeg"]).await.unwrap().unwrap();

    let pool = site.pool.clone().into();
    let LockAttempt::Taken(lock) = worker_lock(&pool, DERIVATIVES_JOB).unwrap() else {
        panic!("nobody holds it")
    };
    idle_look(&site).await;
    assert_eq!(row(&site, film).await.state, DerivativeState::Running);
    assert_eq!(row(&site, lacked).await.state, DerivativeState::None);
    assert!(
        !JobRepo::new(&site.pool)
            .active_of_class(DERIVATIVES_JOB)
            .await
            .unwrap()
    );

    drop(lock);
    look(&site).await.expect("a job ran");
    assert_eq!(row(&site, film).await.attempts, 2);
    assert_eq!(row(&site, lacked).await.attempts, 1);
}
