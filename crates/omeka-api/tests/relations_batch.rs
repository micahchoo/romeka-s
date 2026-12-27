//! The list endpoints batch their per-row relations.
//!
//! Before this change a document asked the database for its media, its
//! item-set memberships, its values and its reverse references itself, so a
//! page's query count scaled with the page size (`verification/perf/README.md`
//! measured that as the list endpoint's limiter). These tests pin the two
//! properties that matter: the query count per page does not grow with the row
//! count, and a document read through a list equals the one read through the
//! member endpoint.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::sync::Once;
use std::sync::atomic::{AtomicUsize, Ordering};

use log::LevelFilter;
use omeka_api::auth::Actor;
use omeka_api::read::response::ApiResponse;
use omeka_api::read::{Api, Params};
use omeka_db::migrate;
use omeka_db::repos::{MediaRepo, SiteBlockAttachmentRepo, SiteRepo};
use omeka_db::rows::{NewMedia, NewSite, NewSiteBlock, NewSiteBlockAttachment, NewSitePage};
use sqlx::ConnectOptions;
use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use support::{admin, base, open_seeded, seed, seed_plain};

fn documents(body: &str) -> Vec<serde_json::Value> {
    match serde_json::from_str(body).unwrap() {
        serde_json::Value::Array(items) => items,
        other => panic!("a list body is an array, got {other}"),
    }
}

fn document_with_id(body: &str, id: u64) -> serde_json::Value {
    documents(body)
        .into_iter()
        .find(|doc| doc["o:id"] == id)
        .unwrap_or_else(|| panic!("no document with o:id {id} in {body}"))
}

// ------------------------------------------------------------- the queries

static QUERIES: AtomicUsize = AtomicUsize::new(0);
static ROWS: AtomicUsize = AtomicUsize::new(0);
static COUNTER: QueryCounter = QueryCounter;
static INSTALL: Once = Once::new();
/// The counter is process-wide, so the tests that read it run one at a time.
static GATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Counts the statements sqlx logs at debug level, and the rows they returned.
struct QueryCounter;

impl log::Log for QueryCounter {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.target() == "sqlx::query" && metadata.level() == log::Level::Debug
    }

    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata()) {
            QUERIES.fetch_add(1, Ordering::Relaxed);
            ROWS.fetch_add(rows_returned(&record.args().to_string()), Ordering::Relaxed);
        }
    }

    fn flush(&self) {}
}

/// The `rows_returned=N` field of one sqlx statement record.
fn rows_returned(record: &str) -> usize {
    let (_, field) = record.split_once("rows_returned=").unwrap();
    let digits = field.split(|c: char| !c.is_ascii_digit()).next().unwrap();
    digits.parse().unwrap()
}

fn install_counter() {
    INSTALL.call_once(|| {
        // The test binary has no logger, so this only affects this process.
        let _ = log::set_logger(&COUNTER);
        log::set_max_level(LevelFilter::Debug);
    });
}

/// A pool that logs every statement sqlx executes.
async fn logged_pool() -> SqlitePool {
    install_counter();
    let options = SqliteConnectOptions::new()
        .in_memory(true)
        .foreign_keys(true)
        .log_statements(LevelFilter::Debug);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .unwrap();
    migrate(&pool).await.unwrap();
    pool
}

/// Run one `search` and return its answer and the statements it ran.
async fn counted_search(api: &Api<'_>, resource: &str, query: &str) -> (ApiResponse, usize) {
    QUERIES.store(0, Ordering::Relaxed);
    let response = api.search(resource, &Params::parse(query)).await.unwrap();
    let count = QUERIES.load(Ordering::Relaxed);
    (response, count)
}

/// The list path issues the same number of queries for a small page and a large
/// one, and that number is a property of the relations, not of the rows.
#[tokio::test]
async fn items_list_query_count_is_bounded_by_the_page_size() {
    let _gate = GATE.lock().await;
    let pool = logged_pool().await;
    let db = omeka_db::DbPool::from(pool.clone());
    let seed = seed(&pool, 40).await;
    let api = Api::load(&db, base(), admin(seed.user)).await.unwrap();

    let (small, small_count) = counted_search(&api, "items", "per_page=2").await;
    let (large, large_count) = counted_search(&api, "items", "per_page=20").await;

    assert_eq!(documents(&small.body).len(), 2);
    assert_eq!(documents(&large.body).len(), 20);
    // The page's queries: the filtered list, then one per relation (media,
    // item-set memberships, site memberships, values, the annotations' values,
    // the reverse references, the referenced resources, the thumbnail assets,
    // the template properties).
    assert_eq!(
        small_count, large_count,
        "the query count grows with the page: {small_count} at 2 rows, {large_count} at 20"
    );
    assert!(
        large_count <= 10,
        "a page of 20 rows ran {large_count} queries; the batched path runs a fixed few"
    );
    eprintln!("items list: 2 rows {small_count} queries, 20 rows {large_count} queries");
    pool.close().await;
}

/// A page in id order reads its own rows, not every row the filter matches, in
/// both directions. Descending is the order the admin's Items page opens with.
#[tokio::test]
async fn an_items_page_in_id_order_reads_only_its_rows() {
    let _gate = GATE.lock().await;
    let pool = logged_pool().await;
    let db = omeka_db::DbPool::from(pool.clone());
    let seed = seed_plain(&pool, 200).await;
    let api = Api::load(&db, base(), admin(seed.user)).await.unwrap();

    for order in ["asc", "desc"] {
        ROWS.store(0, Ordering::Relaxed);
        let query = format!("per_page=2&sort_by=id&sort_order={order}");
        let (page, _) = counted_search(&api, "items", &query).await;
        let rows = ROWS.load(Ordering::Relaxed);
        assert_eq!(documents(&page.body).len(), 2);
        assert!(
            (2..100).contains(&rows),
            "a page of 2 of 200 items in {order} order read {rows} rows"
        );
    }
    pool.close().await;
}

/// The media list does the same: the admin's Media page opens with the newest.
#[tokio::test]
async fn a_media_page_in_id_order_reads_only_its_rows() {
    let _gate = GATE.lock().await;
    let pool = logged_pool().await;
    let db = omeka_db::DbPool::from(pool.clone());
    let seed = seed_plain(&pool, 1).await;
    for _ in 0..200 {
        MediaRepo::new(&pool)
            .create(&NewMedia {
                item_id: seed.items[0],
                ..NewMedia::default()
            })
            .await
            .unwrap();
    }
    let api = Api::load(&db, base(), admin(seed.user)).await.unwrap();

    for order in ["asc", "desc"] {
        ROWS.store(0, Ordering::Relaxed);
        let query = format!("per_page=2&sort_by=id&sort_order={order}");
        let (page, _) = counted_search(&api, "media", &query).await;
        let rows = ROWS.load(Ordering::Relaxed);
        assert_eq!(documents(&page.body).len(), 2);
        assert!(
            (2..100).contains(&rows),
            "a page of 2 of 200 media in {order} order read {rows} rows"
        );
    }
    pool.close().await;
}

/// The other list endpoints that repeat the shape batch the same way.
#[tokio::test]
async fn every_list_query_count_is_bounded() {
    let _gate = GATE.lock().await;
    let pool = logged_pool().await;
    let db = omeka_db::DbPool::from(pool.clone());
    let seed = seed(&pool, 20).await;
    let api = Api::load(&db, base(), admin(seed.user)).await.unwrap();

    for resource in ["items", "item_sets", "media", "value_annotations"] {
        let (small, small_count) = counted_search(&api, resource, "per_page=1").await;
        let (_large, large_count) = counted_search(&api, resource, "per_page=10").await;
        assert_eq!(
            small_count, large_count,
            "{resource}: {small_count} queries at 1 row, {large_count} at 10"
        );
        assert!(
            large_count <= 10,
            "{resource}: a page of 10 rows ran {large_count} queries"
        );
        assert!(
            small.status.is_success(),
            "{resource} answered {}",
            small.status
        );
        eprintln!("{resource}: 1 row {small_count} queries, 10 rows {large_count} queries");
    }
    pool.close().await;
}

/// A list of pages reads its blocks and their attachments together, each in its own order.
#[tokio::test]
async fn more_pages_and_blocks_cost_a_page_list_no_query() {
    let _gate = GATE.lock().await;
    let pool = logged_pool().await;
    let sites = SiteRepo::new(&pool);
    let site = sites
        .create(&NewSite {
            slug: "museum".to_string(),
            is_public: true,
            ..NewSite::default()
        })
        .await
        .unwrap();
    for page in 1..=10 {
        let new = NewSitePage {
            site_id: site.id,
            slug: format!("page-{page}"),
            is_public: true,
            ..NewSitePage::default()
        };
        let page_id = sites.add_page(&new).await.unwrap().id;
        // The last block and attachment made come first.
        for position in [2, 1] {
            let new = NewSiteBlock {
                page_id,
                layout: format!("block {position}"),
                data: serde_json::json!({}),
                layout_data: None,
                position,
            };
            let block_id = sites.add_block(&new).await.unwrap().id;
            for order in [2, 1] {
                let new = NewSiteBlockAttachment {
                    block_id,
                    item_id: None,
                    media_id: None,
                    caption: format!("{page}.{position}.{order}"),
                    position: order,
                };
                SiteBlockAttachmentRepo::new(&pool)
                    .create(&new)
                    .await
                    .unwrap();
            }
        }
    }
    let db = omeka_db::DbPool::from(pool.clone());
    let api = Api::load(&db, base(), Actor::anonymous()).await.unwrap();

    let (_, few) = counted_search(&api, "site_pages", "per_page=2").await;
    let (answer, many) = counted_search(&api, "site_pages", "per_page=10").await;
    assert_eq!(few, many, "queries for 2 and for 10 pages");
    let pages = documents(&answer.body);
    assert_eq!(pages.len(), 10);
    for (page, number) in pages.iter().zip(1..) {
        let blocks = page["o:block"].as_array().unwrap();
        let captions: Vec<&str> = blocks
            .iter()
            .flat_map(|block| block["o:attachment"].as_array().unwrap())
            .map(|attachment| attachment["o:caption"].as_str().unwrap())
            .collect();
        let expected = ["1.1", "1.2", "2.1", "2.2"].map(|place| format!("{number}.{place}"));
        assert_eq!(captions, expected);
    }
    pool.close().await;
}

/// The perf harness's dataset shape. Its page runs the list query and one per
/// relation, and the count does not move with the page size.
#[tokio::test]
async fn the_perf_dataset_page_runs_a_fixed_few_queries() {
    let _gate = GATE.lock().await;
    let pool = logged_pool().await;
    let db = omeka_db::DbPool::from(pool.clone());
    let seed = seed_plain(&pool, 40).await;
    let api = Api::load(&db, base(), admin(seed.user)).await.unwrap();

    let (_, one) = counted_search(&api, "items", "per_page=1").await;
    let (large, twenty_five) = counted_search(&api, "items", "per_page=25").await;

    assert_eq!(documents(&large.body).len(), 25);
    assert_eq!(
        one, twenty_five,
        "the perf-shaped page count moves with the page: {one} at 1 row, {twenty_five} at 25"
    );
    // The filtered list, then media, item-set memberships, site memberships,
    // values, the reverse references and the thumbnail assets. No media,
    // annotation, template, resource value or custom thumbnail is in the
    // dataset, so no further query runs (the asset and site queries return no
    // row but still run).
    assert_eq!(
        twenty_five, 7,
        "the perf-shaped page should run seven queries"
    );
    eprintln!("perf shape: 1 row {one} queries, 25 rows {twenty_five} queries");
    pool.close().await;
}

/// A caller that prints only titles reads the rows and the titles hidden from it, whatever the
/// size of the set. The actor is an author: a role with `view-all` has no hidden title to ask for.
#[tokio::test]
async fn item_titles_run_two_queries_for_a_set_larger_than_a_page() {
    let _gate = GATE.lock().await;
    let pool = logged_pool().await;
    let db = omeka_db::DbPool::from(pool.clone());
    let seed = seed_plain(&pool, 120).await;
    let author = Actor::new(seed.user, "author");
    let api = Api::load(&db, base(), author).await.unwrap();
    let params = Params::parse(&format!("item_set_id={}", seed.item_set.0));

    QUERIES.store(0, Ordering::Relaxed);
    let titles = api.item_titles(&params).await.unwrap();
    let count = QUERIES.load(Ordering::Relaxed);

    let ids: Vec<_> = titles.iter().map(|(id, _)| *id).collect();
    assert_eq!(ids, seed.items);
    assert_eq!(count, 2, "120 titles ran {count} queries");
    pool.close().await;
}

// --------------------------------------------------------- the same document

/// The document of a member read without its revision, which a list does not have.
fn read_alone(body: &str) -> serde_json::Value {
    let mut document: serde_json::Value = serde_json::from_str(body).unwrap();
    document.as_object_mut().unwrap().remove("romeka_revision");
    document
}

/// A listed item carries the same document as the member endpoint, with media,
/// memberships, a resource value, an annotation, a reverse reference and a
/// template in play.
#[tokio::test]
async fn a_listed_item_document_equals_its_single_read() {
    let _gate = GATE.lock().await;
    let (pool, seed) = open_seeded(4).await;
    let db = omeka_db::DbPool::from(pool.clone());
    let api = Api::load(&db, base(), admin(seed.user)).await.unwrap();

    let listed = api
        .search("items", &Params::parse("per_page=25"))
        .await
        .unwrap();
    for item in &seed.items {
        let single = api.read_member("items", &item.0.to_string()).await.unwrap();
        assert_eq!(
            document_with_id(&listed.body, item.0),
            read_alone(&single.body),
            "item {} differs between the list and the member read",
            item.0
        );
    }
    pool.close().await;
}

/// The item set's document reads the first item's primary media, which the
/// batched path loads with the page's other media.
#[tokio::test]
async fn a_listed_item_set_document_equals_its_single_read() {
    let _gate = GATE.lock().await;
    let (pool, seed) = open_seeded(4).await;
    let db = omeka_db::DbPool::from(pool.clone());
    let api = Api::load(&db, base(), admin(seed.user)).await.unwrap();

    let listed = api
        .search("item_sets", &Params::parse("per_page=25"))
        .await
        .unwrap();
    let single = api
        .read_member("item_sets", &seed.item_set.0.to_string())
        .await
        .unwrap();
    assert_eq!(
        document_with_id(&listed.body, seed.item_set.0),
        read_alone(&single.body)
    );
    pool.close().await;
}

/// Every media and annotation document matches its member read.
#[tokio::test]
async fn listed_media_and_annotations_equal_their_single_reads() {
    let _gate = GATE.lock().await;
    let (pool, seed) = open_seeded(4).await;
    let db = omeka_db::DbPool::from(pool.clone());
    let api = Api::load(&db, base(), admin(seed.user)).await.unwrap();

    let listed = api
        .search("media", &Params::parse("per_page=25"))
        .await
        .unwrap();
    for media in &seed.media {
        let single = api
            .read_member("media", &media.0.to_string())
            .await
            .unwrap();
        assert_eq!(
            document_with_id(&listed.body, media.0),
            read_alone(&single.body),
            "media {} differs between the list and the member read",
            media.0
        );
    }

    let listed = api
        .search("value_annotations", &Params::parse("per_page=25"))
        .await
        .unwrap();
    let single = api
        .read_member("value_annotations", &seed.annotation.0.to_string())
        .await
        .unwrap();
    assert_eq!(
        document_with_id(&listed.body, seed.annotation.0),
        read_alone(&single.body),
        "annotation {} differs between the list and the member read",
        seed.annotation.0
    );
    pool.close().await;
}
