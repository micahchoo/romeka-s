//! `romeka media sweep` and the files that have no media row but are not lost: those of a record
//! in the trash, and those of a record that is still to come.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::bulk_site;
use crate::import_site;

use std::fs::{self, File};
use std::io::Read;
use std::ops::Range;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use bulk_site::*;
use import_site::PNG;
use omeka_cli::commands::sweep::{self, MIN_AGE, SweepOptions, SweepReport};
use omeka_db::DbPool;
use omeka_db::ids::ItemId;
use omeka_db::repos::MediaRepo;
use omeka_db::rows::{NewMedia, NewResource};
use omeka_media::store::{Access, FileStore, ListedFile, Store, StoreError};
use serde_json::json;

const HOUR: Duration = Duration::from_secs(3600);

/// Every kind of file a media may own, each with bytes of its own.
fn files_of(storage_id: &str) -> Vec<(String, Vec<u8>)> {
    let mut files = vec![(format!("original/{storage_id}.png"), PNG.to_vec())];
    for (folder, extension) in [
        ("large", "jpg"),
        ("medium", "jpg"),
        ("square", "jpg"),
        ("access", "mp4"),
        ("access", "m4a"),
        ("access", "jpg"),
        ("access", "pdf"),
    ] {
        let path = format!("{folder}/{storage_id}.{extension}");
        let bytes = format!("bytes of {path}").into_bytes();
        files.push((path, bytes));
    }
    files
}

fn tile(folder: &str) -> String {
    format!("{folder}/0,0,512,512/512,512/0/default.jpg")
}

fn put_old(site: &Site, path: &str, bytes: &[u8], age: Duration) {
    site.store.put(bytes, path, None).unwrap();
    File::options()
        .write(true)
        .open(site.files.join(path))
        .unwrap()
        .set_modified(SystemTime::now() - age)
        .unwrap();
}

fn new_media(item: u64, storage_id: &str) -> NewMedia {
    NewMedia {
        resource: NewResource::default(),
        item_id: ItemId(item),
        ingester: "upload".to_string(),
        renderer: "file".to_string(),
        media_type: Some("image/png".to_string()),
        storage_id: Some(storage_id.to_string()),
        extension: Some("png".to_string()),
        size: Some(PNG.len() as i64),
        has_original: true,
        has_thumbnails: true,
        ..NewMedia::default()
    }
}

/// An item with one media, whose files are a day old.
async fn item_with_files(site: &Site, storage_id: &str) -> u64 {
    let item = item(site, storage_id, &[]).await;
    for (path, bytes) in files_of(storage_id) {
        put_old(site, &path, &bytes, 24 * HOUR);
    }
    MediaRepo::new(&site.pool)
        .create(&new_media(item, storage_id))
        .await
        .unwrap();
    item
}

async fn sweep_site(site: &Site, delete: bool) -> SweepReport {
    sweep::run(&SweepOptions {
        database: site.dir.path().join("romeka.db").into(),
        store: Some(site.files.clone()),
        delete,
        force: false,
        min_age: MIN_AGE,
    })
    .await
    .unwrap()
}

async fn delete_run(site: &Site, items: &[u64]) -> u64 {
    preview(site, json!({ "id": items }), json!({ "kind": "delete" })).await["id"]
        .as_u64()
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn an_undo_after_a_sweep_gives_back_every_byte_of_a_delete_that_stopped_at_its_files() {
    let site = site().await;
    let trashed = item_with_files(&site, "trashed").await;
    item_with_files(&site, "live").await;
    for (path, bytes) in files_of("nobody") {
        put_old(&site, &path, &bytes, 24 * HOUR);
    }
    // The folder of the trash cannot be made, so the run ends after the rows of the first item.
    fs::write(site.files.join("trash"), b"in the way").unwrap();
    let id = delete_run(&site, &[trashed]).await;
    assert_eq!(run(&site, id).await["status"], "failed");
    fs::remove_file(site.files.join("trash")).unwrap();
    let (gone, _) = admin(&site, "GET", &format!("/api/items/{trashed}"), None).await;
    assert_eq!(gone, 404, "the rows are in the trash");
    assert!(site.store.exists("original/trashed.png").unwrap());

    let mut nobody: Vec<String> = files_of("nobody")
        .into_iter()
        .map(|(path, _)| path)
        .collect();
    nobody.sort();
    let dry = sweep_site(&site, false).await;
    assert_eq!(dry.orphans, nobody, "only what nothing names");
    assert_eq!(
        sweep_site(&site, true).await,
        dry,
        "a dry run says the same"
    );
    for path in &nobody {
        assert!(!site.store.exists(path).unwrap(), "{path} is gone");
    }

    let undone = undo(&site, id, false).await;
    assert_eq!(undone["status"], "undone", "{undone}");
    for (path, bytes) in files_of("trashed").into_iter().chain(files_of("live")) {
        assert_eq!(site.store.read(&path).unwrap(), bytes, "{path}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn files_a_purge_or_an_undo_gave_up_are_lost_files_again() {
    let site = site().await;
    item_with_files(&site, "kept").await;
    let item = item_with_files(&site, "again").await;
    let id = delete_run(&site, &[item]).await;
    assert_eq!(run(&site, id).await["status"], "done");
    let (status, _) = admin(&site, "POST", "/api/romeka/bulk/trash/purge", None).await;
    assert_eq!(status, 200);
    put_old(&site, "original/again.png", PNG, 24 * HOUR);
    assert_eq!(
        sweep_site(&site, true).await.orphans,
        ["original/again.png"]
    );
}

/// The site's store, which changes the database once the sweep has listed its last folder: the
/// names the sweep read are old from then on.
#[derive(Debug)]
struct Meanwhile {
    inner: FileStore,
    database: PathBuf,
    sql: &'static [&'static str],
}

impl Store for Meanwhile {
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
        self.inner.delete(path)
    }
    fn exists(&self, path: &str) -> Result<bool, StoreError> {
        self.inner.exists(path)
    }
    fn size(&self, path: &str) -> Result<Option<u64>, StoreError> {
        self.inner.size(path)
    }
    fn list(&self, prefix: &str) -> Result<Vec<ListedFile>, StoreError> {
        if prefix == "access" {
            let (database, sql) = (self.database.clone(), self.sql);
            std::thread::spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap();
                runtime.block_on(async {
                    let pool = omeka_db::open_file(&database).await.unwrap();
                    for statement in sql {
                        sqlx::query(sqlx::AssertSqlSafe(*statement))
                            .execute(&pool)
                            .await
                            .unwrap();
                    }
                    pool.close().await;
                });
            })
            .join()
            .unwrap();
        }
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

/// Sweep twice, dry and then with `delete`: `before` runs ahead of each sweep, and `meanwhile`
/// once the sweep has read the names.
async fn sweep_while(
    site: &Site,
    before: &[&'static str],
    meanwhile: &'static [&'static str],
) -> [SweepReport; 2] {
    let store = Meanwhile {
        inner: FileStore::new(&site.files, omeka_server::FILES_URI),
        database: site.dir.path().join("romeka.db"),
        sql: meanwhile,
    };
    let pool = DbPool::from(site.pool.clone());
    let mut reports = Vec::new();
    for delete in [false, true] {
        for statement in before {
            sqlx::query(sqlx::AssertSqlSafe(*statement))
                .execute(&site.pool)
                .await
                .unwrap();
        }
        reports.push(
            sweep::sweep(&pool, &store, delete, false, MIN_AGE)
                .await
                .unwrap(),
        );
    }
    reports.try_into().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_gets_its_row_while_the_sweep_works_stays() {
    let site = site().await;
    let item = item_with_files(&site, "live").await;
    for (path, bytes) in files_of("late") {
        put_old(&site, &path, &bytes, HOUR);
    }
    put_old(&site, "asset/late.png", PNG, HOUR);
    put_old(&site, &tile("iiif/v2/late"), PNG, HOUR);
    put_old(&site, "original/nobody.png", PNG, HOUR);
    MediaRepo::new(&site.pool)
        .create(&new_media(item, "parked"))
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO asset (name, media_type, storage_id, extension)
         VALUES ('logo', 'image/png', 'parked', 'png')",
    )
    .execute(&site.pool)
    .await
    .unwrap();
    let [dry, swept] = sweep_while(
        &site,
        &[
            "UPDATE media SET storage_id = 'parked' WHERE storage_id = 'late'",
            "UPDATE asset SET storage_id = 'parked' WHERE storage_id = 'late'",
        ],
        &[
            "UPDATE media SET storage_id = 'late' WHERE storage_id = 'parked'",
            "UPDATE asset SET storage_id = 'late' WHERE storage_id = 'parked'",
        ],
    )
    .await;
    assert_eq!(dry.orphans, ["original/nobody.png"]);
    assert_eq!(swept, dry);
    for (path, bytes) in files_of("late") {
        assert_eq!(site.store.read(&path).unwrap(), bytes, "{path}");
    }
    assert!(site.store.exists("asset/late.png").unwrap());
    assert!(site.store.exists(&tile("iiif/v2/late")).unwrap());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sweep_takes_the_tiles_of_pictures_that_are_gone() {
    let site = site().await;
    item_with_files(&site, "live").await;
    let trashed = item_with_files(&site, "trashed").await;
    let id = delete_run(&site, &[trashed]).await;
    assert_eq!(run(&site, id).await["status"], "done");
    // The first servers that made tiles had no folder for the version.
    let kept = ["iiif/live", "iiif/v2/live"];
    let lost = [
        "iiif/gone",
        "iiif/v2/gone",
        "iiif/v2/live2",
        "iiif/v2/trashed",
    ];
    for folder in kept.iter().chain(&lost) {
        site.store.put(PNG, &tile(folder), None).unwrap();
        // Earlier versions stored every answer, also at sizes `info.json` does not offer.
        let other = format!("{folder}/square/!7,7/0/default.png");
        site.store.put(PNG, &other, None).unwrap();
    }
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("file"), b"keep me").unwrap();
    std::os::unix::fs::symlink(outside.path(), site.files.join("iiif/v2/link")).unwrap();
    std::os::unix::fs::symlink(outside.path(), site.files.join("iiif/v2/gone/link")).unwrap();

    let dry = sweep_site(&site, false).await;
    assert_eq!(dry.tile_folders, lost);
    assert!(dry.orphans.is_empty(), "{dry:?}");
    for folder in lost {
        assert!(site.store.exists(&tile(folder)).unwrap(), "{folder}");
    }

    assert_eq!(sweep_site(&site, true).await, dry);
    for folder in lost {
        assert!(!site.files.join(folder).exists(), "{folder}");
    }
    for folder in kept {
        assert!(site.store.exists(&tile(folder)).unwrap(), "{folder}");
    }
    assert!(outside.path().join("file").exists());
    assert_eq!(sweep_site(&site, true).await, SweepReport::default());
    assert_eq!(undo(&site, id, false).await["status"], "undone");
    assert_eq!(site.store.read("original/trashed.png").unwrap(), PNG);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_comes_to_the_trash_while_the_sweep_works_stays() {
    let site = site().await;
    let item = item_with_files(&site, "trashed").await;
    let id = delete_run(&site, &[item]).await;
    assert_eq!(run(&site, id).await["status"], "done");
    for (path, bytes) in files_of("trashed") {
        site.store.delete(&format!("trash/{path}")).unwrap();
        put_old(&site, &path, &bytes, HOUR);
    }
    // Out of the trash for the first read, and back in it for the second.
    let reports = sweep_while(
        &site,
        &["UPDATE romeka_bulk_target SET state = 'restored'"],
        &["UPDATE romeka_bulk_target SET state = 'done'"],
    )
    .await;
    for report in reports {
        assert!(report.orphans.is_empty(), "{report:?}");
    }
    assert_eq!(undo(&site, id, false).await["status"], "undone");
    for (path, bytes) in files_of("trashed") {
        assert_eq!(site.store.read(&path).unwrap(), bytes, "{path}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn files_stored_since_a_running_import_started_stay_until_it_ends() {
    let site = site().await;
    item_with_files(&site, "kept").await;
    // The import works on one large record: its first file is stored, its row is still to come.
    put_old(&site, "original/slow.png", PNG, HOUR);
    put_old(&site, "original/before.png", PNG, 5 * HOUR);
    sqlx::raw_sql(
        "INSERT INTO job (id, status, class, args, started)
         VALUES (900, 'in_progress', 'Romeka\\Job\\ImportRun', '{}', datetime('now', '-2 hours'));
         INSERT INTO romeka_import (sources, plan, status, job_id, summary, created, saved)
         VALUES ('[]', '{}', 'running', 900, json_object('heartbeat', datetime('now')),
                 datetime('now', '-3 hours'), datetime('now', '-3 hours'));",
    )
    .execute(&site.pool)
    .await
    .unwrap();

    let dry = sweep_site(&site, false).await;
    assert_eq!(dry.orphans, ["original/before.png"]);
    assert_eq!(dry.importing, 1);
    assert_eq!(sweep_site(&site, true).await, dry);
    assert!(site.store.exists("original/slow.png").unwrap());

    // A worker that died stores nothing more.
    sqlx::query("UPDATE romeka_import SET summary = '{\"heartbeat\": \"2026-01-01 00:00:00\"}'")
        .execute(&site.pool)
        .await
        .unwrap();
    assert_eq!(sweep_site(&site, true).await.orphans, ["original/slow.png"]);
}
