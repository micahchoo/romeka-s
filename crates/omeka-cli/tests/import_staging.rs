//! Files that arrive by upload, end to end (`docs/import-v2.md`, "Arrival"):
//! a ZIP unpacked by the unzip job (scenario S11's decoded name and escaping
//! entry), scanned from the store, and run into media; and a ZIP bomb
//! refused by the job with its reason as the last log line.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::import_site;

use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use import_site::{Site, jpeg, site, zip_of};
use omeka_api::import::run::RUN_JOB;
use omeka_api::import::staging::{self, Limits};
use omeka_api::import::unzip::UNZIP_JOB;
use omeka_api::messages;
use omeka_db::DbPool;
use omeka_db::ids::{ImportId, JobId};
use omeka_db::repos::{JobFilter, JobRepo, Paging, UploadRepo};
use omeka_db::rows::{ImportStatus, JobRow, NewJob};
use omeka_media::store::Store;
use omeka_server::JobDispatch;
use serde_json::json;

const LIMITS: Limits = Limits {
    max_file: 64 * 1024 * 1024,
    max_total: 64 * 1024 * 1024,
};

async fn staging_draft(site: &Site, pattern: &str) -> u64 {
    let made = site
        .send(
            "POST",
            "/api/romeka/imports",
            Some(json!({ "sources": [{ "kind": "staging", "id": "up" }] })),
        )
        .await;
    assert_eq!(made.status, 201, "{}", made.body);
    let draft = made.json();
    let id = draft["id"].as_u64().unwrap();
    let mut plan = draft["plan"].clone();
    plan["structure"]["levels"][0]["grouping"]["pattern"] = json!(pattern);
    let saved = site
        .send(
            "PUT",
            &format!("/api/romeka/imports/{id}"),
            Some(json!({ "plan": plan, "revision": draft["revision"] })),
        )
        .await;
    assert_eq!(saved.status, 200, "{}", saved.body);
    id
}

/// Upload `bytes` at `path` and run the unzip job on it, as the PATCH that
/// brings the last byte of a ZIP does. Answers the ended job.
async fn upload_zip(site: &Site, import: u64, path: &str, bytes: &[u8]) -> JobRow {
    let job = uploaded_zip(site, import, path, bytes).await;
    site.jobs.start(job).unwrap();
    ended_job(site, job).await
}

/// Upload `bytes` at `path` and compose its unzip job, which does not start.
async fn uploaded_zip(site: &Site, import: u64, path: &str, bytes: &[u8]) -> JobId {
    let store: Arc<dyn Store> = site.store.clone();
    let row = staging::create(
        &site.pool,
        ImportId(import),
        path,
        bytes.len() as u64,
        LIMITS,
    )
    .await
    .unwrap();
    staging::append(
        &site.pool,
        &store,
        ImportId(import),
        &row.id,
        0,
        Box::new(std::io::Cursor::new(bytes.to_vec())),
    )
    .await
    .unwrap();
    JobRepo::new(&site.pool)
        .create(&NewJob {
            owner_id: None,
            pid: None,
            status: Some("starting".to_string()),
            class: UNZIP_JOB.to_string(),
            args: Some(json!({ "importId": import, "upload": row.id })),
            log: None,
            started: None,
        })
        .await
        .unwrap()
        .id
}

async fn ended_job(site: &Site, job: JobId) -> JobRow {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let row = JobRepo::new(&site.pool).get(job).await.unwrap().unwrap();
        if matches!(
            row.status.as_deref(),
            Some("completed" | "error" | "stopped")
        ) {
            return row;
        }
        assert!(
            Instant::now() < deadline,
            "job {} stayed {:?}",
            job.0,
            row.status
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_uploaded_zip_is_unpacked_scanned_and_run_into_media() {
    let site = site().await;
    let id = staging_draft(&site, r"^A[^/]*o/(?<identifier>BHC_\d+)\.jpg$").await;
    let photo = jpeg();
    let archive = zip_of(&[
        (b"A\xA4o/BHC_001.jpg", &photo),
        (b"../../escape.jpg", &photo),
    ]);

    let job = upload_zip(&site, id, "batch.zip", &archive).await;

    assert_eq!(job.status.as_deref(), Some("completed"), "{:?}", job.log);
    let log = job.log.unwrap_or_default();
    assert!(
        log.contains("\"../../escape.jpg\" in the ZIP would land outside its folder"),
        "{log}"
    );
    assert!(
        log.contains("The ZIP was unpacked: 1 files were added."),
        "{log}"
    );
    let rows = UploadRepo::new(&site.pool)
        .list(ImportId(id))
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].path, "Año/BHC_001.jpg");

    let scanned = site
        .send("POST", &format!("/api/romeka/imports/{id}/scan"), None)
        .await;
    assert_eq!(scanned.status, 200, "{}", scanned.body);
    let check = site.check(id).await;
    assert!(check["canRun"].as_bool().unwrap(), "{check}");

    let row = site.run(id).await;

    assert_eq!(row.status, ImportStatus::Done, "{:?}", row.summary);
    let media = site.media().await;
    assert_eq!(media.len(), 1, "{:?}", row.summary);
    assert_eq!(media[0].source.as_deref(), Some("BHC_001.jpg"));
    assert_eq!(media[0].size, Some(photo.len() as i64));
    assert!(
        media[0].has_thumbnails,
        "a small staged file gets thumbnails"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_zip_bomb_is_refused_by_the_job_and_nothing_stays() {
    let site = site().await;
    let id = staging_draft(&site, r"^(?<identifier>.+)$").await;
    let mut encoder = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::best());
    std::io::Write::write_all(&mut encoder, &vec![0; 12 * 1024 * 1024]).unwrap();
    let packed = encoder.finish().unwrap();
    let mut archive = zip_of(&[(b"bomb.bin", &packed)]);
    // Mark the entry deflated and give its true unpacked size and CRC.
    let mut crc = flate2::Crc::new();
    crc.update(&vec![0; 12 * 1024 * 1024]);
    let central = archive.len() - 22 - (46 + 8);
    for at in [0, central] {
        let shift = if at == 0 { 0 } else { 2 };
        archive[at + 8 + shift..at + 10 + shift].copy_from_slice(&8_u16.to_le_bytes());
        archive[at + 14 + shift..at + 18 + shift].copy_from_slice(&crc.sum().to_le_bytes());
        archive[at + 22 + shift..at + 26 + shift]
            .copy_from_slice(&(12_u32 * 1024 * 1024).to_le_bytes());
    }

    let job = upload_zip(&site, id, "bomb.zip", &archive).await;

    assert_eq!(job.status.as_deref(), Some("error"));
    let log = job.log.unwrap_or_default();
    assert!(
        log.trim_end().ends_with(
            "The ZIP was refused: \"bomb.bin\" unpacks to more than 100 times its packed size. Nothing from it was added."
        ),
        "{log}"
    );
    assert!(
        UploadRepo::new(&site.pool)
            .list(ImportId(id))
            .await
            .unwrap()
            .is_empty()
    );
}

/// A write of the log stores all of it again, so a write per note costs the square of the notes.
#[tokio::test(flavor = "multi_thread")]
async fn the_notes_of_a_zip_reach_the_log_in_one_write() {
    let site = site().await;
    let id = staging_draft(&site, r"^(?<identifier>.+)$").await;
    for sql in [
        "CREATE TABLE log_write (id INTEGER PRIMARY KEY)",
        "CREATE TRIGGER count_log_write AFTER UPDATE OF log ON job
         BEGIN INSERT INTO log_write VALUES (NULL); END",
    ] {
        sqlx::query(sql).execute(&site.pool).await.unwrap();
    }
    let names: Vec<String> = (0..50).map(|n| format!("../out{n}.txt")).collect();
    let mut entries: Vec<(&[u8], &[u8])> =
        names.iter().map(|n| (n.as_bytes(), &b"x"[..])).collect();
    entries.push((b"in.txt", b"x"));

    let job = upload_zip(&site, id, "batch.zip", &zip_of(&entries)).await;

    assert_eq!(job.status.as_deref(), Some("completed"), "{:?}", job.log);
    let mut expected: Vec<String> = names.iter().map(messages::import_zip_escapes).collect();
    expected.push(messages::import_zip_unpacked(1));
    let log = job.log.unwrap_or_default();
    assert_eq!(log.lines().collect::<Vec<_>>(), expected);
    let writes: i64 = sqlx::query_scalar("SELECT count(*) FROM log_write")
        .fetch_one(&site.pool)
        .await
        .unwrap();
    assert_eq!(writes, 1, "for 51 lines");
}

fn serve(site: &Site) -> Child {
    serve_with_tools(site, &std::env::var("PATH").unwrap())
}

fn serve_with_tools(site: &Site, path: &str) -> Child {
    Command::new(env!("CARGO_BIN_EXE_romeka"))
        .args(["serve", "--port", "0", "--database"])
        .arg(site.dir.path().join("romeka.db"))
        .arg("--store")
        .arg(&site.files)
        .env("PATH", path)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

/// A server that stops while a ZIP is unpacked unpacks it again when it starts, once.
#[tokio::test(flavor = "multi_thread")]
async fn a_zip_whose_unpack_was_cut_off_is_unpacked_when_the_server_starts() {
    let site = site().await;
    let id = staging_draft(&site, r"^(?<identifier>BHC_\d+)\.jpg$").await;
    let photo = jpeg();
    let zip = zip_of(&[(b"BHC_001.jpg", &photo), (b"BHC_002.jpg", &photo)]);
    let cut = uploaded_zip(&site, id, "box.zip", &zip).await;
    let pool: DbPool = site.pool.clone().into();
    let boot = async || {
        omeka_server::settle_dead_jobs(&pool).await;
        omeka_server::resume_unzips(&pool, site.jobs.as_ref()).await;
    };
    let unpacks = async || {
        let filter = JobFilter {
            class: Some(UNZIP_JOB.to_string()),
            ..JobFilter::default()
        };
        JobRepo::new(&site.pool)
            .list(&filter, &Paging::default())
            .await
            .unwrap()
    };

    boot().await;
    assert_eq!(unpacks().await.len(), 1, "it can still start");

    // Past Linux's largest `pid_max`, so no process has it.
    JobRepo::new(&site.pool)
        .start(cut, "4194305")
        .await
        .unwrap();
    boot().await;

    let jobs = unpacks().await;
    assert_eq!(jobs.len(), 2);
    let again = ended_job(&site, jobs[1].id).await;
    assert_eq!(again.status.as_deref(), Some("completed"), "{again:?}");
    let uploads = UploadRepo::new(&site.pool);
    let paths = async || {
        let rows = uploads.list(ImportId(id)).await.unwrap();
        let mut paths: Vec<_> = rows.into_iter().map(|row| row.path).collect();
        paths.sort();
        paths
    };
    assert_eq!(paths().await, ["BHC_001.jpg", "BHC_002.jpg"]);

    boot().await;
    assert_eq!(unpacks().await.len(), 2, "nothing is left to unpack");

    // `romeka serve` does it too.
    let cut = uploaded_zip(&site, id, "more.zip", &zip_of(&[(b"BHC_003.jpg", &photo)])).await;
    JobRepo::new(&site.pool)
        .start(cut, "4194305")
        .await
        .unwrap();
    let mut server = serve(&site);
    let until = Instant::now() + Duration::from_secs(20);
    while paths().await.contains(&"more.zip".to_string()) && Instant::now() < until {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    server.kill().unwrap();
    server.wait().unwrap();
    assert_eq!(paths().await, ["BHC_001.jpg", "BHC_002.jpg", "BHC_003.jpg"]);
}

/// When only the unpack dies, the server ends its row and leaves the ZIP to its next start.
#[tokio::test(flavor = "multi_thread")]
async fn a_zip_whose_unpack_died_under_a_live_server_waits_for_the_next_start() {
    let site = site().await;
    let id = staging_draft(&site, r"^(?<identifier>BHC_\d+)\.jpg$").await;
    // Many files, so that the unpack is still at work when it is killed.
    let names: Vec<_> = (0..6000).map(|n| format!("BHC_{n}.jpg")).collect();
    let photo = jpeg();
    let entries: Vec<_> = names.iter().map(|n| (n.as_bytes(), &photo[..])).collect();
    let cut = uploaded_zip(&site, id, "box.zip", &zip_of(&entries)).await;
    let jobs = JobRepo::new(&site.pool);
    jobs.start(cut, "4194305").await.unwrap();
    let unpacks = async || {
        let filter = JobFilter {
            class: Some(UNZIP_JOB.to_string()),
            ..JobFilter::default()
        };
        jobs.list(&filter, &Paging::default()).await.unwrap()
    };
    let until = Instant::now() + Duration::from_secs(60);

    let mut server = serve(&site);
    let (job, pid) = loop {
        assert!(Instant::now() < until, "no unpack began");
        if let Some(JobRow {
            id, pid: Some(pid), ..
        }) = unpacks().await.get(1)
        {
            break (*id, pid.clone());
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    };
    let killed = Command::new("kill").args(["-KILL", &pid]).status();
    assert!(killed.unwrap().success());
    let ended = ended_job(&site, job).await;
    assert_eq!(ended.status.as_deref(), Some("error"), "{ended:?}");
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(unpacks().await.len(), 2, "the live server starts no other");
    server.kill().unwrap();
    server.wait().unwrap();

    let mut server = serve(&site);
    while unpacks().await.len() == 2 && Instant::now() < until {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let all = unpacks().await;
    let again = ended_job(&site, all[2].id).await;
    assert_eq!(again.status.as_deref(), Some("completed"), "{again:?}");
    server.kill().unwrap();
    server.wait().unwrap();
    assert_eq!(unpacks().await.len(), 3);
    let uploads = UploadRepo::new(&site.pool);
    assert_eq!(uploads.list(ImportId(id)).await.unwrap().len(), names.len());
}

/// The worker of an import dies while it looks at a film. The server ends its job, and its next
/// start goes on with the import, which is done once each film is decided. The ZIP it came from is
/// not unpacked again.
#[tokio::test(flavor = "multi_thread")]
async fn an_import_whose_worker_died_at_a_film_is_finished_by_the_next_start() {
    let site = site().await;
    let id = staging_draft(&site, r"^(?<identifier>BHC_\d+)\.(?:jpg|mkv)$").await;
    let film = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/media-kinds/video.mkv"
    );
    let film = std::fs::read(film).unwrap();
    let zip = zip_of(&[(b"BHC_001.jpg", &jpeg()), (b"BHC_002.mkv", &film)]);
    let unpacked = upload_zip(&site, id, "box.zip", &zip).await;
    assert_eq!(unpacked.status.as_deref(), Some("completed"));
    let scan = format!("/api/romeka/imports/{id}/scan");
    assert_eq!(site.send("POST", &scan, None).await.status, 200);
    let jobs = JobRepo::new(&site.pool);
    let of_class = async |class: &str| {
        let filter = JobFilter {
            class: Some(class.to_string()),
            ..JobFilter::default()
        };
        jobs.list(&filter, &Paging::default()).await.unwrap()
    };

    // A first worker writes every record and is gone.
    let gate = site.store.hold_read(".mkv");
    let first = JobId::from(site.start(id).await);
    let reached = tokio::task::spawn_blocking(move || {
        let reached = gate.reached.recv_timeout(Duration::from_secs(60));
        reached.map(|()| gate.release)
    });
    let release = reached.await.unwrap().expect("the run looks at its film");
    for task in site.jobs.tasks.lock().unwrap().drain(..) {
        task.abort();
    }
    drop(release);
    jobs.finish(first, "error").await.unwrap();

    // The second is a process of a server, and dies while `ffprobe` does not answer.
    let tools = tempfile::tempdir().unwrap();
    let asked = tools.path().join("asked");
    omeka_media::testing::write_script(
        &tools.path().join("ffprobe"),
        &format!("#!/bin/sh\n: > '{}'\nexec sleep 20\n", asked.display()),
    )
    .unwrap();
    let path = format!(
        "{}:{}",
        tools.path().display(),
        std::env::var("PATH").unwrap()
    );
    let mut server = serve_with_tools(&site, &path);
    let until = Instant::now() + Duration::from_secs(60);
    while !asked.exists() {
        assert!(Instant::now() < until, "no worker looked at the film");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(site.row(id).await.status, ImportStatus::Running);
    let second = of_class(RUN_JOB).await.remove(1);
    let killed = Command::new("kill")
        .args(["-KILL", second.pid.as_deref().unwrap()])
        .status();
    assert!(killed.unwrap().success());
    let ended = ended_job(&site, second.id).await;
    assert_eq!(ended.status.as_deref(), Some("error"), "{ended:?}");
    let shown = format!("/api/romeka/imports/{id}");
    let shown = site.send("GET", &shown, None).await.json();
    assert_eq!(shown["status"], "run_failed", "{shown}");
    server.kill().unwrap();
    server.wait().unwrap();

    let mut server = serve(&site);
    while site.row(id).await.status != ImportStatus::Done {
        assert!(Instant::now() < until, "{:?}", site.row(id).await);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    server.kill().unwrap();
    server.wait().unwrap();
    let decided: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM romeka_media_derivative WHERE kind = 'access_copy'",
    )
    .fetch_one(&site.pool)
    .await
    .unwrap();
    assert_eq!(decided, 2);
    assert_eq!(site.items().await.len(), 2);
    assert_eq!(of_class(RUN_JOB).await.len(), 3);
    assert_eq!(of_class(UNZIP_JOB).await.len(), 1);
}

/// A ZIP that was refused is gone, and one that the person removed stays removed.
#[tokio::test(flavor = "multi_thread")]
async fn a_start_unpacks_no_zip_that_is_not_there() {
    let site = site().await;
    let id = staging_draft(&site, r"^(?<identifier>BHC_\d+)\.jpg$").await;
    let refused = upload_zip(&site, id, "bad.zip", b"no archive").await;
    assert_eq!(refused.status.as_deref(), Some("error"));
    let cut = uploaded_zip(&site, id, "box.zip", &zip_of(&[(b"BHC_001.jpg", &jpeg())])).await;
    let jobs = JobRepo::new(&site.pool);
    jobs.finish(cut, "error").await.unwrap();
    let store: Arc<dyn Store> = site.store.clone();
    let zip = UploadRepo::new(&site.pool)
        .list(ImportId(id))
        .await
        .unwrap();
    staging::remove(&site.pool, &store, ImportId(id), &zip[0].id)
        .await
        .unwrap();

    omeka_server::resume_unzips(&site.pool.clone().into(), site.jobs.as_ref()).await;

    let all = jobs
        .list(&JobFilter::default(), &Paging::default())
        .await
        .unwrap();
    assert!(
        all.iter().all(|job| job.status.as_deref() == Some("error")),
        "{all:?}"
    );
}
