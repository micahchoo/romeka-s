//! When the lines of a file check reach the job's log. A write stores the whole log again, so the
//! check writes lines together, and a line still does not wait for the file after it.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::Read;
use std::ops::Range;
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use omeka_api::fixity::check_all;
use omeka_db::DbPool;
use omeka_db::ids::JobId;
use omeka_db::repos::{ItemRepo, JobRepo, MediaRepo};
use omeka_db::rows::{NewItem, NewJob, NewMedia};
use omeka_media::store::{Access, ListedFile, Store, StoreError};
use sqlx::SqlitePool;

/// A store that holds nothing. It answers for the file `slow` only when the test lets it.
#[derive(Debug)]
struct Empty {
    release: Mutex<Receiver<()>>,
}

impl Store for Empty {
    fn size(&self, path: &str) -> Result<Option<u64>, StoreError> {
        if path.contains("slow") {
            // An error means the test ended first.
            let _ = self.release.lock().unwrap().recv();
        }
        Ok(None)
    }
    fn put(&self, _: &[u8], _: &str, _: Option<&str>) -> Result<(), StoreError> {
        unreachable!("a check writes no file")
    }
    fn put_stream(
        &self,
        _: &mut dyn Read,
        _: Option<u64>,
        _: &str,
        _: Option<&str>,
    ) -> Result<u64, StoreError> {
        unreachable!("a check writes no file")
    }
    fn read(&self, _: &str) -> Result<Vec<u8>, StoreError> {
        unreachable!("a missing file is not read")
    }
    fn read_range(&self, _: &str, _: Range<u64>) -> Result<Vec<u8>, StoreError> {
        unreachable!("a missing file is not read")
    }
    fn delete(&self, _: &str) -> Result<bool, StoreError> {
        unreachable!("a check deletes no file")
    }
    fn exists(&self, _: &str) -> Result<bool, StoreError> {
        Ok(false)
    }
    fn list(&self, _: &str) -> Result<Vec<ListedFile>, StoreError> {
        Ok(Vec::new())
    }
    fn list_folders(&self, _: &str) -> Result<Vec<String>, StoreError> {
        Ok(Vec::new())
    }
    fn delete_folder(&self, _: &str) -> Result<(), StoreError> {
        unreachable!("a check deletes no file")
    }
    fn url(&self, path: &str, _: Access) -> String {
        path.to_string()
    }
}

struct Site {
    _dir: tempfile::TempDir,
    pool: SqlitePool,
    job: JobId,
}

/// A site with one media per name, each with a recorded SHA-256 unless its name says `bare`.
async fn site(names: &[String]) -> Site {
    let dir = tempfile::tempdir().unwrap();
    let pool = omeka_db::open_file(dir.path().join("romeka.db"))
        .await
        .unwrap();
    omeka_db::migrate(&pool).await.unwrap();
    let item = ItemRepo::new(&pool)
        .create(&NewItem::default())
        .await
        .unwrap()
        .id();
    for name in names {
        MediaRepo::new(&pool)
            .create(&NewMedia {
                item_id: item,
                ingester: "upload".to_string(),
                renderer: "file".to_string(),
                storage_id: Some(name.clone()),
                extension: Some("bin".to_string()),
                sha256: (!name.contains("bare")).then(|| "00".repeat(32)),
                has_original: true,
                ..NewMedia::default()
            })
            .await
            .unwrap();
    }
    let job = JobRepo::new(&pool)
        .create(&NewJob {
            owner_id: None,
            pid: None,
            status: Some("in_progress".to_string()),
            class: "Romeka\\Job\\FixityCheck".to_string(),
            args: Some(serde_json::json!({})),
            log: None,
            started: None,
        })
        .await
        .unwrap()
        .id;
    // Counts the writes of the log, whoever makes them.
    for sql in [
        "CREATE TABLE log_write (id INTEGER PRIMARY KEY)",
        "CREATE TRIGGER count_log_write AFTER UPDATE OF log ON job
         BEGIN INSERT INTO log_write VALUES (NULL); END",
    ] {
        sqlx::query(sql).execute(&pool).await.unwrap();
    }
    Site {
        _dir: dir,
        pool,
        job,
    }
}

async fn log(site: &Site) -> String {
    let row = JobRepo::new(&site.pool).get(site.job).await.unwrap();
    row.unwrap().log.unwrap_or_default()
}

#[tokio::test(flavor = "multi_thread")]
async fn many_problem_files_take_few_writes_and_lose_no_line() {
    let names: Vec<String> = (0..600)
        .map(|n| format!("{}{n}", if n % 2 == 0 { "bare" } else { "gone" }))
        .collect();
    let site = site(&names).await;
    let (_release, wait) = channel();
    let store: Arc<dyn Store> = Arc::new(Empty {
        release: Mutex::new(wait),
    });
    let run = check_all(&DbPool::from(site.pool.clone()), &store, site.job)
        .await
        .unwrap();
    assert_eq!(run.unrecorded, 300);
    assert_eq!(run.record.missing.len(), 300);

    let log = log(&site).await;
    let lines: Vec<&str> = log.lines().collect();
    assert_eq!(lines.len(), 601, "a line per file, then the summary");
    // The item is the first resource, so the media ids follow it.
    let first = lines[0].split([' ', ':']).nth(1).unwrap();
    let first: usize = first.parse().unwrap();
    for (n, line) in lines[..600].iter().enumerate() {
        assert!(
            line.starts_with(&format!("media {}: ", first + n)),
            "{line}"
        );
    }
    assert_eq!(
        lines[600],
        "Checked 300 files: 0 ok, 0 differ, 300 missing, 0 unreadable. 300 had no SHA-256 to compare."
    );
    let writes: i64 = sqlx::query_scalar("SELECT count(*) FROM log_write")
        .fetch_one(&site.pool)
        .await
        .unwrap();
    // Two on a fast machine; a slow one writes again every few seconds.
    assert!(writes < 30, "{writes} writes for 601 lines");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_line_does_not_wait_for_the_slow_file_after_it() {
    let names = ["gone1", "gone2", "slow"].map(str::to_string);
    let site = site(&names).await;
    let (release, wait) = channel();
    let store: Arc<dyn Store> = Arc::new(Empty {
        release: Mutex::new(wait),
    });
    let pool = DbPool::from(site.pool.clone());
    let job = site.job;
    let check = tokio::spawn(async move { check_all(&pool, &store, job).await });
    let mut lines = 0;
    for _ in 0..300 {
        lines = log(&site).await.lines().count();
        if lines == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(
        lines, 2,
        "both lines are there while the third file is read"
    );
    release.send(()).unwrap();
    assert_eq!(check.await.unwrap().unwrap().record.missing.len(), 3);
    assert_eq!(log(&site).await.lines().count(), 4);
}
