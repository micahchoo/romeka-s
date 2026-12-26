//! The purge of the trash against a store that refuses a file, a store that does not answer, and a
//! purge that is killed: it empties what it can, and keeps the snapshot of what it cannot. And the
//! runs that move files to and from a bucket, whose every answer takes time.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod bulk_site;
mod import_site;
mod made_s3;

use std::io::Read;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use bulk_site::*;
use import_site::{PNG, site_with};
use made_s3::MadeS3;
use omeka_api::bulk::{PurgeScope, Purged, purge};
use omeka_db::DbPool;
use omeka_db::ids::ItemId;
use omeka_db::repos::MediaRepo;
use omeka_db::rows::{NewMedia, NewResource};
use omeka_media::store::{Access, FileStore, ListedFile, Store, StoreError};
use serde_json::json;

/// A store whose deletes fail in the way `trouble` says.
#[derive(Debug)]
struct Troubled {
    inner: FileStore,
    trouble: Trouble,
    asked: AtomicUsize,
}

#[derive(Debug)]
enum Trouble {
    /// It refuses to delete this file.
    Refuses(&'static str),
    /// It answers nothing.
    Down,
    /// The process dies at the n-th delete.
    Kills(usize),
}

impl Store for Troubled {
    fn put(&self, bytes: &[u8], path: &str, media_type: Option<&str>) -> Result<(), StoreError> {
        self.inner.put(bytes, path, media_type)
    }
    fn put_stream(
        &self,
        reader: &mut dyn Read,
        size_hint: Option<u64>,
        path: &str,
        media_type: Option<&str>,
    ) -> Result<u64, StoreError> {
        self.inner.put_stream(reader, size_hint, path, media_type)
    }
    fn read(&self, path: &str) -> Result<Vec<u8>, StoreError> {
        self.inner.read(path)
    }
    fn read_range(&self, path: &str, range: Range<u64>) -> Result<Vec<u8>, StoreError> {
        self.inner.read_range(path, range)
    }
    fn delete(&self, path: &str) -> Result<bool, StoreError> {
        let asked = self.asked.fetch_add(1, Ordering::SeqCst) + 1;
        match &self.trouble {
            Trouble::Refuses(refused) if *refused == path => Err(broken(path)),
            Trouble::Down => Err(broken(path)),
            Trouble::Kills(at) if *at == asked => panic!("killed at {path}"),
            _ => self.inner.delete(path),
        }
    }
    fn exists(&self, path: &str) -> Result<bool, StoreError> {
        match self.trouble {
            Trouble::Down => Err(broken(path)),
            _ => self.inner.exists(path),
        }
    }
    fn size(&self, path: &str) -> Result<Option<u64>, StoreError> {
        self.inner.size(path)
    }
    fn list(&self, prefix: &str) -> Result<Vec<ListedFile>, StoreError> {
        self.inner.list(prefix)
    }
    fn list_folders(&self, prefix: &str) -> Result<Vec<String>, StoreError> {
        self.inner.list_folders(prefix)
    }
    fn delete_folder(&self, folder: &str) -> Result<(), StoreError> {
        self.inner.delete_folder(folder)
    }
    fn url(&self, path: &str, access: Access) -> String {
        self.inner.url(path, access)
    }
}

fn broken(path: &str) -> StoreError {
    StoreError::Remote {
        path: path.to_string(),
        message: "refused".to_string(),
    }
}

fn store(site: &Site, trouble: Trouble) -> Troubled {
    Troubled {
        inner: FileStore::new(&site.files, omeka_server::FILES_URI),
        trouble,
        asked: AtomicUsize::new(0),
    }
}

/// `count` items in the trash, one file each: `original/scan0.png` and so on. The run's id.
async fn trashed(site: &Site, count: usize) -> u64 {
    let mut items = Vec::new();
    for n in 0..count {
        let item = item(site, &format!("Letter {n}"), &[]).await;
        site.store
            .put(PNG, &format!("original/scan{n}.png"), None)
            .unwrap();
        MediaRepo::new(&site.pool)
            .create(&NewMedia {
                resource: NewResource::default(),
                item_id: ItemId(item),
                ingester: "upload".to_string(),
                renderer: "file".to_string(),
                storage_id: Some(format!("scan{n}")),
                extension: Some("png".to_string()),
                has_original: true,
                ..NewMedia::default()
            })
            .await
            .unwrap();
        items.push(item);
    }
    let previewed = preview(site, json!({ "id": items }), json!({ "kind": "delete" })).await;
    let id = previewed["id"].as_u64().unwrap();
    assert_eq!(run(site, id).await["status"], "done");
    id
}

/// How many records the trash still holds, and how many of their files.
async fn left(site: &Site) -> (i64, usize) {
    let snapshots = sqlx::query_scalar(
        "SELECT COUNT(*) FROM romeka_bulk_target WHERE image IS NOT NULL AND state <> 'restored'",
    )
    .fetch_one(&site.pool)
    .await
    .unwrap();
    (
        snapshots,
        site.store.list("trash/original").unwrap().len()
            + site.store.list("original").unwrap().len(),
    )
}

async fn purge_all(site: &Site, trouble: Trouble) -> Result<Purged, omeka_api::bulk::BulkError> {
    let pool = DbPool::from(site.pool.clone());
    purge(&pool, &store(site, trouble), PurgeScope::All).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_cannot_go_holds_back_its_own_record_only() {
    let site = site().await;
    // More than the purge reads at once, with the stuck record among the first.
    trashed(&site, 103).await;
    let stuck = "trash/original/scan1.png";
    let purged = purge_all(&site, Trouble::Refuses(stuck)).await.unwrap();
    assert_eq!((purged.items, purged.failed), (102, 1));
    assert!(purged.first_failure.unwrap().contains(stuck));
    assert_eq!(
        left(&site).await,
        (1, 1),
        "the stuck record keeps its snapshot"
    );
    assert_eq!(site.store.read(stuck).unwrap(), PNG);

    let again = purge_all(&site, Trouble::Refuses(stuck)).await.unwrap();
    assert_eq!((again.runs, again.items, again.failed), (0, 0, 1));
    assert_eq!(left(&site).await, (1, 1));

    // The store is repaired.
    let last = purge_all(&site, Trouble::Refuses("")).await.unwrap();
    assert_eq!((last.items, last.failed), (1, 0));
    assert_eq!(left(&site).await, (0, 0));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_snapshot_that_cannot_be_read_holds_back_its_own_record_only() {
    let site = site().await;
    trashed(&site, 3).await;
    sqlx::query(
        "UPDATE romeka_bulk_target SET image = '{}'
         WHERE item_id = (SELECT MIN(item_id) FROM romeka_bulk_target)",
    )
    .execute(&site.pool)
    .await
    .unwrap();
    let purged = purge_all(&site, Trouble::Refuses("")).await.unwrap();
    assert_eq!((purged.items, purged.failed), (2, 1));
    assert_eq!(left(&site).await, (1, 1), "its file stays with it");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_store_that_does_not_answer_is_asked_about_one_record_and_loses_nothing() {
    let site = site().await;
    trashed(&site, 3).await;
    let down = store(&site, Trouble::Down);
    let pool = DbPool::from(site.pool.clone());
    assert!(purge(&pool, &down, PurgeScope::All).await.is_err());
    assert_eq!(down.asked.load(Ordering::SeqCst), 1);
    assert_eq!(left(&site).await, (3, 3));
    let purged = purge_all(&site, Trouble::Refuses("")).await.unwrap();
    assert_eq!(purged.items, 3);
    assert_eq!(left(&site).await, (0, 0));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_purge_killed_at_any_delete_goes_on_at_the_next_one() {
    let site = site().await;
    trashed(&site, 3).await;
    // Each record is ten deletes: its original and four access copies, in the trash and in place.
    for at in [1, 2, 9, 12] {
        let pool = DbPool::from(site.pool.clone());
        let store = Arc::new(store(&site, Trouble::Kills(at)));
        let killed = tokio::spawn(async move {
            purge(&pool, store.as_ref(), PurgeScope::All)
                .await
                .map(drop)
                .ok()
        });
        assert!(killed.await.unwrap_err().is_panic());
        let (snapshots, files) = left(&site).await;
        assert!(files as i64 <= snapshots, "a file without a snapshot");
    }
    assert_eq!(
        left(&site).await.0,
        2,
        "the last kill came after one record"
    );
    let purged = purge_all(&site, Trouble::Refuses("")).await.unwrap();
    assert_eq!((purged.items, purged.failed), (2, 0));
    assert_eq!(left(&site).await, (0, 0));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_purge_leaves_trash_that_is_not_due_and_the_button_says_it_failed() {
    let site = site().await;
    let due = trashed(&site, 1).await;
    let fresh = item(&site, "Fresh", &[]).await;
    let previewed = preview(&site, json!({ "id": [fresh] }), json!({ "kind": "delete" })).await;
    let young = previewed["id"].as_u64().unwrap();
    assert_eq!(run(&site, young).await["status"], "done");
    sqlx::query("UPDATE romeka_bulk SET ended = '2000-01-01 00:00:00' WHERE id = ?")
        .bind(due as i64)
        .execute(&site.pool)
        .await
        .unwrap();
    // A folder in the place of the file: the file system refuses to delete it.
    let stuck = site.files.join("trash/original/scan0.png");
    std::fs::remove_file(&stuck).unwrap();
    std::fs::create_dir_all(stuck.join("inside")).unwrap();

    let pool = DbPool::from(site.pool.clone());
    let purged = purge(&pool, site.store.as_ref(), PurgeScope::Due)
        .await
        .unwrap();
    assert_eq!((purged.runs, purged.items, purged.failed), (1, 0, 1));
    assert_eq!(undo(&site, young, false).await["status"], "undone");

    let again = preview(&site, json!({ "id": [fresh] }), json!({ "kind": "delete" })).await;
    let again = again["id"].as_u64().unwrap();
    assert_eq!(run(&site, again).await["status"], "done");
    let (status, refused) = admin(&site, "POST", "/api/romeka/bulk/trash/purge", None).await;
    assert_eq!(status, 500, "{refused}");
    assert_eq!(left(&site).await.0, 1, "the rest is emptied");

    std::fs::remove_dir_all(&stuck).unwrap();
    let (status, purged) = admin(&site, "POST", "/api/romeka/bulk/trash/purge", None).await;
    assert_eq!(status, 200, "{purged}");
    assert_eq!(
        purged,
        json!({ "runs": 0, "items": 1, "media": 0, "itemSets": 0 })
    );
}

/// A site on a bucket in this process, with `count` items in the trash, and their run.
async fn trashed_on_a_bucket(count: usize) -> (Site, MadeS3, u64) {
    let bucket = MadeS3::start();
    let store = bucket.store();
    let site = site_with(|_| Arc::new(store)).await;
    let run = trashed(&site, count).await;
    (site, bucket, run)
}

async fn start_undo(site: &Site, run: u64) {
    let undo = format!("/api/romeka/bulk/{run}/undo");
    let (status, answer) = admin(site, "POST", &undo, Some(json!({}))).await;
    assert_eq!(status, 200, "{answer}");
}

async fn heartbeat(site: &Site, run: u64) -> Option<String> {
    sqlx::query_scalar("SELECT heartbeat FROM romeka_bulk WHERE id = ?")
        .bind(run as i64)
        .fetch_one(&site.pool)
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_whose_files_move_slowly_goes_on_beating() {
    let (site, bucket, run) = trashed_on_a_bucket(5).await;
    bucket.wait(Duration::from_millis(600));
    start_undo(&site, run).await;
    let first = heartbeat(&site, run).await;
    while heartbeat(&site, run).await == first {
        assert!(left(&site).await.0 > 0, "every record is back with no beat");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(left(&site).await.0 > 0, "the beat came at the end only");
    bucket.wait(Duration::ZERO);
    assert_eq!(settled(&site, run).await["status"], "undone");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_undo_whose_work_was_closed_puts_no_more_records_back() {
    let (site, bucket, run) = trashed_on_a_bucket(4).await;
    bucket.wait(Duration::from_millis(50));
    start_undo(&site, run).await;
    let began = Instant::now();
    while left(&site).await.0 == 4 {
        assert!(
            began.elapsed() < Duration::from_secs(30),
            "no record came back"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    sqlx::query("UPDATE romeka_bulk SET heartbeat = '2000-01-01 00:00:00'")
        .execute(&site.pool)
        .await
        .unwrap();
    assert_eq!(settled(&site, run).await["status"], "partly_undone");
    let workers = std::mem::take(&mut *site.jobs.tasks.lock().unwrap());
    for worker in workers {
        worker.await.unwrap();
    }
    let still = left(&site).await.0;
    assert!((1..4).contains(&still), "{still} records are in the trash");

    bucket.wait(Duration::ZERO);
    assert_eq!(undo(&site, run, false).await["status"], "undone");
    assert_eq!(left(&site).await, (0, 4));
    assert_eq!(
        bucket.keys(),
        [0, 1, 2, 3].map(|n| format!("original/scan{n}.png"))
    );
}
