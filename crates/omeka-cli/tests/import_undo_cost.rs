//! What an undo and its preview read and write as an import grows.
//!
//! The counter is process-wide, so this file holds one test per measure and
//! runs them one at a time.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod import_site;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use import_site::{Site, jpeg, site};
use omeka_db::rows::{ImportRow, ImportStatus};
use serde_json::{Value, json};

static ROWS: AtomicUsize = AtomicUsize::new(0);
static STORES: AtomicUsize = AtomicUsize::new(0);
static COUNTER: Counter = Counter;
static GATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Counts the rows the statements return, and the writes of an import's summary.
struct Counter;

impl log::Log for Counter {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.target() == "sqlx::query"
    }

    fn log(&self, record: &log::Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let record = record.args().to_string();
        if let Some((_, field)) = record.split_once("rows_returned=") {
            let digits = field.split(|c: char| !c.is_ascii_digit()).next().unwrap();
            ROWS.fetch_add(digits.parse().unwrap(), Ordering::Relaxed);
        }
        if record.contains("UPDATE romeka_import SET summary") {
            STORES.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn flush(&self) {}
}

/// An import of `items` items with `files` files each, and the counter on.
async fn imported(items: usize, files: usize) -> (Site, u64) {
    let _ = log::set_logger(&COUNTER);
    log::set_max_level(log::LevelFilter::Debug);
    let site = site().await;
    let jpeg = jpeg();
    for n in 1..=items {
        for file in 1..=files {
            site.write_object(&format!("Things/AF_{n:03}_{file:03}.jpg"), &jpeg);
        }
    }
    let id = site
        .draft(|plan| {
            plan["grouping"]["pattern"] =
                json!(r"^(?:[^/]+/)*(?<identifier>AF_\d{3})_(?<part>\d+)\.jpg$");
        })
        .await;
    assert_eq!(site.run(id).await.status, ImportStatus::Done);
    // What the job reads after the import's end is not the undo's.
    site.jobs_ended().await;
    assert_eq!(site.items().await.len(), items);
    (site, id)
}

/// The rows the preview reads for each row of the import's ledger.
async fn read_for_each(items: usize, files: usize) -> usize {
    let (site, id) = imported(items, files).await;
    previewed(&site, id, items, files).await
}

async fn previewed(site: &Site, id: u64, items: usize, files: usize) -> usize {
    ROWS.store(0, Ordering::Relaxed);
    let reply = site
        .send(
            "GET",
            &format!("/api/romeka/imports/{id}/undo/preview"),
            None,
        )
        .await;
    let rows = ROWS.load(Ordering::Relaxed);
    assert_eq!(reply.status, 200, "{}", reply.body);
    let preview = reply.json();
    assert_eq!(preview["remove"]["items"], items, "{preview}");
    assert_eq!(preview["remove"]["media"], files * items, "{preview}");
    rows / ((1 + files) * items)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_preview_reads_no_more_for_each_file_of_a_larger_import() {
    let _gate = GATE.lock().await;
    let small = read_for_each(5, 2).await;
    let large = read_for_each(20, 2).await;
    // Not the same number: the reads of the server beside the preview count too.
    assert!(
        large < 2 * small,
        "{small} rows for each resource of 5 items, {large} of 20"
    );
}

/// The rows the preview of one item with `files` files reads for each file, and those of its undo.
async fn one_item(files: usize) -> (usize, usize) {
    let (site, id) = imported(1, files).await;
    let preview = previewed(&site, id, 1, files).await;
    ROWS.store(0, Ordering::Relaxed);
    let row = undone(&site, id).await;
    assert_eq!(row.status, ImportStatus::Undone);
    assert!(site.media().await.is_empty());
    (preview, ROWS.load(Ordering::Relaxed) / files)
}

/// Undo the import and wait for the end.
async fn undone(site: &Site, id: u64) -> ImportRow {
    let began = Instant::now();
    let started = site
        .send("POST", &format!("/api/romeka/imports/{id}/undo"), None)
        .await;
    assert_eq!(started.status, 200, "{}", started.body);
    loop {
        let row = site.row(id).await;
        if row.status != ImportStatus::Undoing {
            return row;
        }
        assert!(began.elapsed() < Duration::from_secs(60), "stayed undoing");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_item_with_more_files_is_not_read_more_often_for_each_file() {
    let _gate = GATE.lock().await;
    let (preview, small) = one_item(10).await;
    let (previews, large) = one_item(40).await;
    assert!(
        previews < 2 * preview,
        "preview: {preview} rows, then {previews}"
    );
    assert!(large < 2 * small, "undo: {small} rows, then {large}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_undo_that_keeps_much_does_not_store_its_report_for_each_resource() {
    let _gate = GATE.lock().await;
    let (site, id) = imported(25, 2).await;
    site.a_second_later().await;
    sqlx::query("UPDATE resource SET modified = '2099-01-01 00:00:00'")
        .execute(&site.pool)
        .await
        .unwrap();
    STORES.store(0, Ordering::Relaxed);
    let began = Instant::now();
    let row = undone(&site, id).await;
    let stores = STORES.load(Ordering::Relaxed);
    let seconds = usize::try_from(began.elapsed().as_secs()).unwrap();

    assert_eq!(row.status, ImportStatus::PartlyUndone);
    let report: Value = row.summary.unwrap()["undo"].clone();
    assert_eq!(report["progress"], json!({ "done": 75, "total": 75 }));
    assert_eq!(report["kept"].as_array().map(Vec::len), Some(75));
    // Two writes, the heartbeat and the report, for each of the first 51, then
    // once a second and at the end.
    assert!(
        stores <= 2 * (51 + seconds + 2),
        "{stores} writes of the summary in {seconds} s for 75 resources"
    );
}
