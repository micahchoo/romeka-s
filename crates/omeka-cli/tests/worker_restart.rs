//! What a dead derivative worker or file check leaves behind, and who takes it up. The lock a job
//! holds while it runs is what says that it lives, so the worker here is a process of its own.

#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::import_site;

use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use import_site::{Site, jpeg, site};
use omeka_api::dead_jobs::{self, Unstarted, worker_lock};
use omeka_api::derivatives::{DERIVATIVES_JOB, queue_worker};
use omeka_api::fixity::CHECK_JOB;
use omeka_cli::commands::derivatives::{self, DerivativeOptions};
use omeka_cli::jobs::{JobStatus, Runner};
use omeka_db::ids::{JobId, MediaId};
use omeka_db::repos::{ItemRepo, JobRepo, MediaDerivativeRepo, MediaRepo};
use omeka_db::rows::{
    DerivativeKind, DerivativeRow, DerivativeState, JobRow, NewDerivative, NewItem, NewJob,
    NewMedia,
};
use omeka_db::{DbPool, LockAttempt};

/// Past Linux's largest `pid_max` (2^22): how a process in another container looks from here.
const UNSEEN_PID: &str = "4194305";

fn pool(site: &Site) -> DbPool {
    site.pool.clone().into()
}

/// A stored original with one waiting row of `kind`.
async fn waiting(site: &Site, storage_id: &str, kind: DerivativeKind) -> MediaId {
    let item = ItemRepo::new(&site.pool)
        .create(&NewItem::default())
        .await
        .unwrap()
        .id();
    let film = kind != DerivativeKind::Thumbnail;
    let (extension, media_type) = if film {
        ("avi", "video/x-msvideo")
    } else {
        ("jpg", "image/jpeg")
    };
    let original = site
        .files
        .join(format!("original/{storage_id}.{extension}"));
    std::fs::create_dir_all(original.parent().unwrap()).unwrap();
    std::fs::write(original, jpeg()).unwrap();
    let media = MediaRepo::new(&site.pool)
        .create(&NewMedia {
            item_id: item,
            ingester: "upload".to_string(),
            renderer: "file".to_string(),
            media_type: Some(media_type.to_string()),
            storage_id: Some(storage_id.to_string()),
            extension: Some(extension.to_string()),
            has_original: true,
            ..NewMedia::default()
        })
        .await
        .unwrap()
        .id();
    let new = NewDerivative {
        media_id: media,
        kind,
    };
    let tool = (kind == DerivativeKind::AccessCopy).then_some("ffmpeg");
    MediaDerivativeRepo::new(&site.pool)
        .plan(&new, DerivativeState::Pending, None, tool)
        .await
        .unwrap();
    media
}

async fn row(site: &Site, media: MediaId) -> DerivativeRow {
    MediaDerivativeRepo::new(&site.pool)
        .for_media(media)
        .await
        .unwrap()
        .remove(0)
}

async fn job(site: &Site, id: JobId) -> JobRow {
    JobRepo::new(&site.pool).get(id).await.unwrap().unwrap()
}

/// A job row that says it runs as `pid`.
async fn running_as(site: &Site, class: &str, pid: &str) -> JobId {
    JobRepo::new(&site.pool)
        .create(&NewJob {
            owner_id: None,
            pid: Some(pid.to_string()),
            status: Some("in_progress".to_string()),
            class: class.to_string(),
            args: None,
            log: None,
            started: None,
        })
        .await
        .unwrap()
        .id
}

/// Every start of a worker, as a create, the hourly sweep and the office pass do it.
async fn next_worker(site: &Site) -> Option<JobId> {
    queue_worker(&pool(site), None).await.unwrap()
}

/// `romeka job run` in its own process, with commands that never end in place of ffmpeg.
struct Worker {
    child: Child,
    _tools: tempfile::TempDir,
}

impl Worker {
    fn start(site: &Site, job: JobId) -> Self {
        let tools = tempfile::tempdir().unwrap();
        for name in ["ffmpeg", "ffprobe"] {
            omeka_media::testing::write_script(
                &tools.path().join(name),
                "#!/bin/sh\nexec /bin/sleep 20\n",
            )
            .unwrap();
        }
        let child = Command::new(env!("CARGO_BIN_EXE_romeka"))
            .args(["job", "run", &job.0.to_string(), "--database"])
            .arg(site.dir.path().join("romeka.db"))
            .arg("--store")
            .arg(&site.files)
            .env("PATH", tools.path())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        Self {
            child,
            _tools: tools,
        }
    }

    /// End it as an out-of-memory kill or the end of its container does.
    fn kill(mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
    }
}

async fn until(what: &str, mut done: impl AsyncFnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !done().await {
        assert!(Instant::now() < deadline, "{what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A live worker in another container keeps its row and its job. When it dies, the next start ends
/// the job and queues the file again.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_is_taken_back_from_a_dead_worker_and_never_from_a_live_one() {
    let site = site().await;
    let film = waiting(&site, "film", DerivativeKind::AccessCopy).await;
    let first = next_worker(&site).await.expect("a worker");
    let worker = Worker::start(&site, first);
    until("the worker makes the film", async || {
        row(&site, film).await.state == DerivativeState::Running
    })
    .await;
    // From here its process cannot be seen, as from another container.
    sqlx::query("UPDATE job SET pid = ? WHERE id = ?")
        .bind(UNSEEN_PID)
        .bind(first.0 as i64)
        .execute(&site.pool)
        .await
        .unwrap();
    waiting(&site, "photo", DerivativeKind::Thumbnail).await;

    assert_eq!(next_worker(&site).await, None, "one worker is enough");
    omeka_server::settle_dead_jobs(&pool(&site)).await;
    let held = row(&site, film).await;
    assert_eq!((held.state, held.attempts), (DerivativeState::Running, 1));
    assert_eq!(
        job(&site, first).await.status.as_deref(),
        Some("in_progress")
    );

    worker.kill();
    let second = next_worker(&site).await.expect("a new worker");
    assert_ne!(second, first);
    assert_eq!(job(&site, first).await.status.as_deref(), Some("error"));
    let back = row(&site, film).await;
    assert_eq!(
        (back.state, back.progress),
        (DerivativeState::Pending, None)
    );
}

/// The office worker's pass counts a film that is being made as waiting. It must still look whether
/// anybody makes it, or a restart of that container alone would leave it.
#[tokio::test(flavor = "multi_thread")]
async fn a_pass_with_nothing_else_to_do_takes_a_file_back_and_makes_it() {
    let site = site().await;
    let photo = waiting(&site, "photo", DerivativeKind::Thumbnail).await;
    let claimed = MediaDerivativeRepo::new(&site.pool)
        .claim_next(&["ffmpeg"])
        .await
        .unwrap();
    assert_eq!(claimed.map(|row| row.media_id), Some(photo));
    let dead = running_as(&site, DERIVATIVES_JOB, &std::process::id().to_string()).await;

    derivatives::run(&DerivativeOptions {
        database: site.dir.path().join("romeka.db").into(),
        store: Some(site.files.clone()),
        retry: true,
        redo: None,
        media: None,
    })
    .await
    .unwrap();

    let made = MediaDerivativeRepo::new(&site.pool)
        .get(photo, DerivativeKind::Thumbnail)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(made.state, DerivativeState::Ready);
    assert_eq!(job(&site, dead).await.status.as_deref(), Some("error"));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_third_cut_off_run_fails_the_file_and_retry_opens_it() {
    let site = site().await;
    let film = waiting(&site, "film", DerivativeKind::AccessCopy).await;
    let repo = MediaDerivativeRepo::new(&site.pool);
    let cut_off = async || {
        repo.claim_next(&["ffmpeg"]).await.unwrap().expect("a row");
        if let Some(worker) = next_worker(&site).await {
            JobRepo::new(&site.pool)
                .finish(worker, "error")
                .await
                .unwrap();
        }
        row(&site, film).await
    };

    for run in 1..=2 {
        let left = cut_off().await;
        assert_eq!((left.state, left.attempts), (DerivativeState::Pending, run));
    }
    let failed = cut_off().await;
    assert_eq!(
        (failed.state, failed.attempts),
        (DerivativeState::Failed, 3)
    );
    assert!(failed.finished.is_some());
    let shown = site
        .send("GET", &format!("/api/media/{}", film.0), None)
        .await
        .json();
    let shown = &shown["o-module-romeka:access"];
    assert_eq!(shown["state"], "failed", "{shown}");
    assert_eq!(
        shown["reason"], "the server or its worker stopped each time before this file was done",
        "{shown}"
    );

    let path = format!("/api/romeka/media/{}/derivatives/retry", film.0);
    let retried = site.send("POST", &path, None).await;
    assert_eq!(retried.status, 200, "{}", retried.body);
    assert_ne!(row(&site, film).await.state, DerivativeState::Failed);
}

/// After a restart another process, here this one, can have the number a dead job recorded.
#[tokio::test(flavor = "multi_thread")]
async fn a_dead_job_whose_pid_is_in_use_again_is_ended() {
    let site = site().await;
    for class in [DERIVATIVES_JOB, CHECK_JOB] {
        let dead = running_as(&site, class, &std::process::id().to_string()).await;
        let settled = dead_jobs::settle(&pool(&site), Some(class), Unstarted::Kept)
            .await
            .unwrap();
        assert_eq!(settled, [dead], "{class}");
        assert_eq!(job(&site, dead).await.status.as_deref(), Some("error"));

        let live = running_as(&site, class, UNSEEN_PID).await;
        let LockAttempt::Taken(lock) = worker_lock(&pool(&site), class).unwrap() else {
            panic!("the lock of {class} is free");
        };
        omeka_server::settle_dead_jobs(&pool(&site)).await;
        assert_eq!(
            job(&site, live).await.status.as_deref(),
            Some("in_progress"),
            "{class} runs in another container"
        );
        drop(lock);
        omeka_server::settle_dead_jobs(&pool(&site)).await;
        assert_eq!(job(&site, live).await.status.as_deref(), Some("error"));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn many_starts_at_once_give_one_worker() {
    let site = site().await;
    waiting(&site, "photo", DerivativeKind::Thumbnail).await;
    for round in 0..20 {
        // Half of the rounds begin with the row of a dead worker.
        if round % 2 == 0 {
            running_as(&site, DERIVATIVES_JOB, UNSEEN_PID).await;
        }
        let starts: Vec<_> = (0..8)
            .map(|_| {
                let pool = pool(&site);
                tokio::spawn(async move { queue_worker(&pool, None).await.unwrap() })
            })
            .collect();
        let mut workers = Vec::new();
        for start in starts {
            workers.extend(start.await.unwrap());
        }
        assert_eq!(workers.len(), 1, "round {round}: {workers:?}");
        JobRepo::new(&site.pool)
            .finish(workers[0], "completed")
            .await
            .unwrap();
    }
}

/// A worker holds its lock for a moment after its row has ended. A file queued in that moment gets
/// a new worker, which waits for the lock before its row says that it runs.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_queued_as_a_worker_ends_is_made() {
    let site = site().await;
    let LockAttempt::Taken(ending) = worker_lock(&pool(&site), DERIVATIVES_JOB).unwrap() else {
        panic!("nobody holds the lock");
    };
    let photo = waiting(&site, "photo", DerivativeKind::Thumbnail).await;
    let worker = next_worker(&site).await.expect("a worker for the file");

    let run = tokio::spawn({
        let pool = pool(&site);
        let store = site.store.clone();
        async move {
            let env = omeka_cli::jobs::JobEnv {
                store,
                ..Default::default()
            };
            Runner::with_env(&pool, env).run(worker).await.unwrap()
        }
    });
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(job(&site, worker).await.status.as_deref(), Some("starting"));
    drop(ending);

    assert_eq!(run.await.unwrap(), JobStatus::Completed);
    assert_eq!(row(&site, photo).await.state, DerivativeState::Ready);
    assert!(Path::new(&site.files).join("large/photo.jpg").is_file());
    let LockAttempt::Taken(_) = worker_lock(&pool(&site), DERIVATIVES_JOB).unwrap() else {
        panic!("a worker that ended holds nothing");
    };
}

/// A worker is started with no terminal, so what a tool says reaches a person only through the log of
/// the server, which is the worker's stderr.
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_says_on_stderr_which_tool_failed() {
    let site = site().await;
    waiting(&site, "film", DerivativeKind::Poster).await;
    let job = next_worker(&site).await.expect("a worker");
    let tools = tempfile::tempdir().unwrap();
    for name in ["ffmpeg", "ffprobe"] {
        omeka_media::testing::write_script(&tools.path().join(name), "#!/bin/sh\nexit 1\n")
            .unwrap();
    }

    let ended = Command::new(env!("CARGO_BIN_EXE_romeka"))
        .args(["job", "run", &job.0.to_string(), "--database"])
        .arg(site.dir.path().join("romeka.db"))
        .arg("--store")
        .arg(&site.files)
        .env("PATH", tools.path())
        .output()
        .unwrap();

    let said = String::from_utf8(ended.stderr).unwrap();
    assert!(said.contains("tool=\"ffmpeg\""), "{said}");
    assert_eq!(
        String::from_utf8(ended.stdout).unwrap(),
        format!("job {} completed\n", job.0),
        "the answer of the command stays alone on stdout"
    );
}
