//! What the files of one item cost its public page and its manifest to read. Its own test binary,
//! because the statement counter is process-wide.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;
#[path = "common/watched_store.rs"]
mod watched_store;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::http::StatusCode;
use common::{get, router_with_any_store, send, site_pool};
use omeka_media::store::{FileStore, Store};
use omeka_media::tool::Tools;
use sqlx::SqlitePool;
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};
use watched_store::WatchedStore;

static STATEMENTS: AtomicU64 = AtomicU64::new(0);
/// The stored files read since the test cleared it.
static READ: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// The tests in this file run one at a time, because they share the counters.
static GATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct Counter;

impl<S: tracing::Subscriber> Layer<S> for Counter {
    fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
        if event.metadata().target() == "sqlx::query" {
            STATEMENTS.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Count from here on. The first caller installs the counter for the process.
fn install_counter() {
    static INSTALL: std::sync::Once = std::sync::Once::new();
    INSTALL.call_once(|| {
        tracing::subscriber::set_global_default(tracing_subscriber::registry().with(Counter))
            .unwrap();
    });
}

/// Whether a read of an original waits for others, and how many wait now and did at most.
static MEETING: AtomicBool = AtomicBool::new(false);
static WAITING: AtomicU64 = AtomicU64::new(0);
static MOST: AtomicU64 = AtomicU64::new(0);

/// While the test asks for it, an original is read when seven others are asked for, or after a
/// while.
fn meet(path: &str) {
    if !MEETING.load(Ordering::SeqCst) || !path.starts_with("original/") {
        return;
    }
    let mine = WAITING.fetch_add(1, Ordering::SeqCst) + 1;
    MOST.fetch_max(mine, Ordering::SeqCst);
    let start = Instant::now();
    while MOST.load(Ordering::SeqCst) < 8 && start.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(1));
    }
    // One more than eight would come while these stay.
    std::thread::sleep(Duration::from_millis(20));
    WAITING.fetch_sub(1, Ordering::SeqCst);
}

const ITEM: i64 = 900;

struct Museum {
    app: Router,
    pool: SqlitePool,
    store: FileStore,
    _dir: tempfile::TempDir,
}

/// A site with one public item that has no file.
async fn museum() -> Museum {
    install_counter();
    let dir = tempfile::tempdir().unwrap();
    let store = FileStore::new(dir.path(), "/files");
    let (pool, _) = site_pool().await;
    run(
        &pool,
        &format!(
            "INSERT INTO resource (id, title, is_public, created, resource_type) \
             VALUES ({ITEM}, 'Album', 1, '2026-01-01 00:00:00', 'Omeka\\Entity\\Item'); \
             INSERT INTO item (id) VALUES ({ITEM}); \
             INSERT INTO item_site (item_id, site_id) \
             SELECT {ITEM}, id FROM site WHERE slug = 'museum'"
        ),
    )
    .await;
    let watched = WatchedStore {
        on_delete: None,
        inner: store.clone(),
        on_write: None,
        on_read: |_: &str| {},
        on_range: |path| {
            READ.lock().unwrap().push(path.to_string());
            meet(path);
        },
    };
    Museum {
        app: router_with_any_store(pool.clone(), Arc::new(watched)),
        pool,
        store,
        _dir: dir,
    }
}

async fn run(pool: &SqlitePool, sql: &str) {
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
        .execute(pool)
        .await
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
}

/// Give the item this file of the corpus at `position`. Its id is `1000 + position`.
async fn add_file(museum: &Museum, position: i64, name: &str, media_type: &str) {
    let corpus = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/media-kinds");
    let bytes = std::fs::read(format!("{corpus}/{name}")).unwrap();
    let extension = name.rsplit('.').next().unwrap();
    let original = format!("original/file{position}.{extension}");
    museum.store.put(&bytes, &original, None).unwrap();
    let file = 1000 + position;
    let pictured = media_type != "audio/mpeg";
    if pictured {
        let picture = std::fs::read(format!("{corpus}/image.jpg")).unwrap();
        let large = format!("large/file{position}.jpg");
        museum.store.put(&picture, &large, None).unwrap();
    }
    run(
        &museum.pool,
        &format!(
            "INSERT INTO resource (id, title, is_public, created, resource_type) \
             VALUES ({file}, 'File', 1, '2026-01-01 00:00:00', 'Omeka\\Entity\\Media'); \
             INSERT INTO media (id, item_id, ingester, renderer, media_type, storage_id, \
             extension, has_original, has_thumbnails, position) VALUES ({file}, {ITEM}, 'upload', \
             'file', '{media_type}', 'file{position}', '{extension}', 1, {pictured}, {position})"
        ),
    )
    .await;
}

async fn page(museum: &Museum, uri: &str) -> String {
    STATEMENTS.store(0, Ordering::Relaxed);
    READ.lock().unwrap().clear();
    let answer = send(museum.app.clone(), get(uri, false)).await;
    assert_eq!(answer.status, StatusCode::OK, "{uri}: {}", answer.body);
    answer.body
}

/// The database can be on another machine, where each statement waits for the network.
#[tokio::test]
async fn more_files_cost_an_item_page_no_statement() {
    let _gate = GATE.lock().await;
    for (name, media_type) in [
        ("image.jpg", "image/jpeg"),
        ("audio.mp3", "audio/mpeg"),
        ("doc.pdf", "application/pdf"),
    ] {
        let museum = museum().await;
        let uri = format!("/s/museum/item/{ITEM}");
        let mut counts = Vec::new();
        for positions in [1..=2, 3..=12] {
            for position in positions {
                add_file(&museum, position, name, media_type).await;
            }
            // The first visit records the run time of a recording.
            page(&museum, &uri).await;
            page(&museum, &uri).await;
            counts.push(STATEMENTS.load(Ordering::Relaxed));
        }
        assert!(counts[0] > 0, "the counter saw no statement");
        assert_eq!(counts[0], counts[1], "{name}: 2 and 12 files");
    }
}

/// The page draws the first file only, so the size of the others is not its to wait for.
#[tokio::test]
async fn an_item_page_opens_its_first_file_only() {
    let _gate = GATE.lock().await;
    let museum = museum().await;
    for position in 1..=6 {
        add_file(&museum, position, "image.jpg", "image/jpeg").await;
    }
    page(&museum, &format!("/s/museum/item/{ITEM}")).await;
    let read = READ.lock().unwrap().clone();
    assert_eq!(read, ["original/file1.jpg"]);
}

/// A list measures nothing. The card of a recording that is not the item's first file has its run
/// time after a visit to the item's page.
#[tokio::test]
async fn a_visit_records_the_run_time_that_the_card_of_the_item_prints() {
    let _gate = GATE.lock().await;
    if Tools::on_path().ffprobe().is_none() {
        return;
    }
    let museum = museum().await;
    add_file(&museum, 1, "image.jpg", "image/jpeg").await;
    add_file(&museum, 2, "image.jpg", "image/jpeg").await;
    add_file(&museum, 3, "audio.mp3", "audio/mpeg").await;
    run(
        &museum.pool,
        &format!("UPDATE item SET primary_media_id = 1003 WHERE id = {ITEM}"),
    )
    .await;
    page(&museum, &format!("/s/museum/item/{ITEM}")).await;
    let list = page(&museum, "/s/museum/item?per_page=200").await;
    let card = list
        .split(&format!("/s/museum/item/{ITEM}\""))
        .nth(1)
        .expect("the item's card");
    let card = card.split("</li>").next().unwrap();
    assert!(card.contains("0:01"), "{card}");
}

/// Eight files are measured side by side and no more. The canvases keep the order of the files, and
/// a file that is gone takes only its own canvas away.
#[tokio::test]
async fn a_manifest_measures_eight_files_side_by_side_and_keeps_their_order() {
    let _gate = GATE.lock().await;
    let museum = museum().await;
    for position in 1..=20 {
        add_file(&museum, position, "image.jpg", "image/jpeg").await;
    }
    museum.store.delete("original/file5.jpg").unwrap();
    MOST.store(0, Ordering::SeqCst);
    MEETING.store(true, Ordering::SeqCst);
    let manifest = page(&museum, &format!("/iiif/3/item/{ITEM}/manifest")).await;
    MEETING.store(false, Ordering::SeqCst);
    assert_eq!(MOST.load(Ordering::SeqCst), 8);
    let manifest: serde_json::Value = serde_json::from_str(&manifest).unwrap();
    let canvases: Vec<&str> = manifest["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|canvas| canvas["id"].as_str().unwrap().rsplit('/').next().unwrap())
        .collect();
    let expected: Vec<String> = (1..=20)
        .filter(|position| *position != 5)
        .map(|position| (1000 + position).to_string())
        .collect();
    assert_eq!(canvases, expected);
}
