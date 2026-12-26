//! What the preview of an undo reads as an import grows.
//!
//! The counter is process-wide, so this file holds this one test.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod import_site;

use std::sync::atomic::{AtomicUsize, Ordering};

use import_site::{Site, jpeg, site};
use omeka_db::rows::ImportStatus;
use serde_json::json;

static ROWS: AtomicUsize = AtomicUsize::new(0);
static COUNTER: Counter = Counter;

/// Counts the rows the statements return.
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
    }

    fn flush(&self) {}
}

/// An import of `items` items with two files each, and the counter on.
async fn imported(items: usize) -> (Site, u64) {
    let _ = log::set_logger(&COUNTER);
    log::set_max_level(log::LevelFilter::Debug);
    let site = site().await;
    let jpeg = jpeg();
    for n in 1..=items {
        for side in ["front", "back"] {
            site.write_object(&format!("Things/AF_{n:03}_{side}.jpg"), &jpeg);
        }
    }
    let id = site
        .draft(|plan| {
            plan["grouping"]["pattern"] =
                json!(r"^(?:[^/]+/)*(?<identifier>AF_\d{3})_(?<part>[a-z]+)\.jpg$");
        })
        .await;
    assert_eq!(site.run(id).await.status, ImportStatus::Done);
    assert_eq!(site.items().await.len(), items);
    (site, id)
}

/// The rows the preview reads for each row of the import's ledger.
async fn read_for_each(items: usize) -> usize {
    let (site, id) = imported(items).await;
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
    assert_eq!(preview["remove"]["media"], 2 * items, "{preview}");
    rows / (3 * items)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_preview_reads_no_more_for_each_file_of_a_larger_import() {
    let small = read_for_each(5).await;
    let large = read_for_each(40).await;
    // Not the same number: the reads of the server beside the preview count too.
    assert!(
        large < 2 * small,
        "{small} rows for each resource of 5 items, {large} of 40"
    );
}
