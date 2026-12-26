//! What a run writes as its failures add up, and what it still tells at the end.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod import_site;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use import_site::{col, rule, sheet_plan, site};
use omeka_db::rows::ImportStatus;
use serde_json::{Value, json};

static STORES: AtomicUsize = AtomicUsize::new(0);
static COUNTER: Counter = Counter;

/// Counts the writes of an import's summary. The counter is process-wide, so
/// this file holds this one test.
struct Counter;

impl log::Log for Counter {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.target() == "sqlx::query"
    }

    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata())
            && record
                .args()
                .to_string()
                .contains("UPDATE romeka_import SET summary")
        {
            STORES.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn flush(&self) {}
}

/// A list of items, each with one file at an address.
fn addresses(plan: &mut Value) {
    plan["sheets"] = json!([sheet_plan("list", &["Kind", "Id", "Item", "URL"])]);
    plan["sheets"][0]["rowKind"] = json!({ "column": { "index": 0, "header": "Kind" } });
    plan["sheets"][0]["itemKey"] = json!({ "index": 2, "header": "Item" });
    plan["slots"]["item"]["dcterms:identifier"] = rule(json!([col("list", 1, "Id")]), "first");
    plan["slots"]["media"]["ingester"] =
        rule(json!([{ "from": "constant", "value": "url" }]), "first");
    plan["slots"]["media"]["mediaSource"] = rule(json!([col("list", 3, "URL")]), "first");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_with_many_failures_does_not_store_them_all_after_each_record() {
    let _ = log::set_logger(&COUNTER);
    log::set_max_level(log::LevelFilter::Debug);
    let site = site().await;
    let mut list = String::from("Kind,Id,Item,URL\n");
    for n in 1..=150 {
        // An address on this machine is refused.
        list.push_str(&format!(
            "item,A{n},,\nmedia,,A{n},http://127.0.0.1:9/{n}.png\n"
        ));
    }
    site.write("list.csv", list.as_bytes());
    let id = site.draft(addresses).await;
    let began = Instant::now();
    let row = site.run(id).await;
    let stores = STORES.load(Ordering::Relaxed);
    let seconds = usize::try_from(began.elapsed().as_secs()).unwrap();

    assert_eq!(row.status, ImportStatus::Done);
    assert!(row.may_run(), "the failures can be tried again");
    let summary = row.summary.unwrap();
    assert_eq!(summary["progress"], json!({ "done": 300, "total": 300 }));
    let failures = summary["failures"].as_array().unwrap();
    assert_eq!(failures.len(), 150);
    assert!(
        failures
            .iter()
            .all(|failure| failure["key"] == "server.importSourceRefused")
    );
    // Before the first record, after each of the first 50, then once a second, and at the end.
    assert!(
        stores <= 2 * (1 + 50 + seconds + 2),
        "{stores} writes of the summary in {seconds} s for 150 records"
    );
}
