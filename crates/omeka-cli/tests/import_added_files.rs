//! Files an import adds to an item that is already there: they come after the
//! item's own, and what each one reads does not grow with the item.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod import_site;

use std::sync::atomic::{AtomicUsize, Ordering};

use import_site::{Site, col, jpeg, rule, sheet_plan, site};
use omeka_db::rows::ImportStatus;
use serde_json::{Value, json};

/// The media rows the statements return, counted for the whole process.
static MEDIA_ROWS: AtomicUsize = AtomicUsize::new(0);
static COUNTER: Counter = Counter;
static GATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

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
        if let Some((_, field)) = record.split_once("rows_returned=")
            && record.contains("media.storage_id")
        {
            let digits = field.split(|c: char| !c.is_ascii_digit()).next().unwrap();
            MEDIA_ROWS.fetch_add(digits.parse().unwrap(), Ordering::Relaxed);
        }
    }

    fn flush(&self) {}
}

/// A site with one item, `AF_001`, that holds `files` files.
async fn item_of(files: usize) -> Site {
    let site = site().await;
    let jpeg = jpeg();
    for n in 1..=files {
        site.write_object(&format!("AF_001_{n:03}.jpg"), &jpeg);
    }
    let id = site.draft(by_name).await;
    let row = site.run(id).await;
    site.jobs_ended().await;
    assert_eq!(row.status, ImportStatus::Done, "{:?}", row.summary);
    assert_eq!(names(&site).await.len(), files);
    for n in 1..=files {
        std::fs::remove_file(site.archive.join(format!("AF_001_{n:03}.jpg"))).unwrap();
    }
    site
}

/// Files grouped into items by the start of their names.
fn by_name(plan: &mut Value) {
    plan["grouping"]["pattern"] = json!(r"^(?<identifier>AF_\d{3})_\w+\.jpg$");
    plan["slots"]["item"]["dcterms:identifier"] =
        rule(json!([{ "from": "group", "name": "identifier" }]), "first");
}

/// Files a list names, each with the item it goes to.
fn by_list(plan: &mut Value) {
    plan["grouping"]["pattern"] = json!(r"^(?<identifier>no file)$");
    plan["sheets"] = json!([sheet_plan("files", &["File", "Item"])]);
    plan["sheets"][0]["rowKind"] = json!("media");
    plan["sheets"][0]["itemKey"] = json!({ "index": 1, "header": "Item" });
    plan["sheets"][0]["join"] = json!({
        "on": "fileName", "column": { "index": 0, "header": "File" },
        "normalize": { "caseFold": false, "leadingZeros": false, "separators": false }
    });
    plan["slots"]["media"]["dcterms:title"] = rule(json!([col("files", 0, "File")]), "first");
}

/// Add these files to the item, one import for all.
async fn add(site: &Site, files: &[&str], by: fn(&mut Value)) {
    let jpeg = jpeg();
    let mut list = String::from("File,Item\n");
    for file in files {
        site.write_object(file, &jpeg);
        list.push_str(&format!("{file},AF_001\n"));
    }
    site.write("files.csv", list.as_bytes());
    let id = site
        .draft(|plan| {
            plan["action"]["action"] = json!("append");
            plan["action"]["match"]["item"]["scope"] = json!("all");
            plan["action"]["unmatched"] = json!("create");
            by(plan);
        })
        .await;
    let row = site.run(id).await;
    // What the job reads after the import's end belongs to this import's count.
    site.jobs_ended().await;
    assert_eq!(row.status, ImportStatus::Done, "{:?}", row.summary);
    assert_eq!(row.summary.unwrap()["failures"], json!([]));
    assert_eq!(site.items().await.len(), 1, "no item of their own");
}

/// The names of the item's files, in the order the API shows them.
async fn names(site: &Site) -> Vec<String> {
    let item = site.items().await[0].id().0;
    let shown = site.send("GET", &format!("/api/items/{item}"), None).await;
    let mut names = Vec::new();
    for media in shown.json()["o:media"].as_array().unwrap() {
        let id = media["o:id"].as_u64().unwrap();
        let media = site.send("GET", &format!("/api/media/{id}"), None).await;
        names.push(media.json()["o:source"].as_str().unwrap().to_string());
    }
    names
}

#[tokio::test(flavor = "multi_thread")]
async fn added_files_come_after_the_items_own_when_some_of_those_were_deleted() {
    let _gate = GATE.lock().await;
    for by in [by_name, by_list] {
        let site = item_of(5).await;
        let media = site.media_of(&site.items().await[0]).await;
        for first in &media[..3] {
            let gone = site
                .send("DELETE", &format!("/api/media/{}", first.id().0), None)
                .await;
            assert_eq!(gone.status, 200, "{}", gone.body);
        }

        add(&site, &["AF_001_new1.jpg", "AF_001_new2.jpg"], by).await;

        assert_eq!(
            names(&site).await,
            [
                "AF_001_004.jpg",
                "AF_001_005.jpg",
                "AF_001_new1.jpg",
                "AF_001_new2.jpg"
            ]
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_added_by_a_list_does_not_read_the_items_other_files() {
    let _gate = GATE.lock().await;
    let _ = log::set_logger(&COUNTER);
    log::set_max_level(log::LevelFilter::Debug);
    let mut read = Vec::new();
    for held in [2, 40] {
        let site = item_of(held).await;
        MEDIA_ROWS.store(0, Ordering::Relaxed);
        add(&site, &["AF_001_new1.jpg", "AF_001_new2.jpg"], by_list).await;
        read.push(MEDIA_ROWS.load(Ordering::Relaxed));
    }
    assert_eq!(read[0], read[1], "an item of 2 files, and one of 40");
}
