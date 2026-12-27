//! What the files a site page's blocks attach cost to read, save and preview. Its own test binary,
//! because the statement counter is process-wide.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::ops::RangeInclusive;
use std::sync::atomic::{AtomicU64, Ordering};

use axum::http::StatusCode;
use common::{append_key, get, json_request, router, send, site_pool};
use serde_json::{Value, json};
use sqlx::SqlitePool;
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};

static STATEMENTS: AtomicU64 = AtomicU64::new(0);
/// The tests in this file run one at a time, because they share the counter.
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

const PAGE: &str = "/s/museum/page/pictures";

async fn run(pool: &SqlitePool, sql: &str) {
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
        .execute(pool)
        .await
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
}

/// A page of a media block and an item-with-metadata block, both without attachments.
async fn page(pool: &SqlitePool) {
    run(
        pool,
        "INSERT INTO site_page (id, site_id, slug, title, is_public, created) \
         SELECT 700, id, 'pictures', 'Pictures', 1, '2026-01-01 00:00:00' FROM site \
         WHERE slug = 'museum'; \
         INSERT INTO site_page_block (id, page_id, layout, data, position) \
         VALUES (701, 700, 'media', '{}', 1), (702, 700, 'itemWithMetadata', '{}', 2)",
    )
    .await;
}

/// Give both blocks more items, each with its picture, which is stored as `stored{item}`.
async fn add_pictures(pool: &SqlitePool, items: RangeInclusive<i64>) {
    for item in items {
        let file = item + 1000;
        run(
            pool,
            &format!(
                "INSERT INTO resource (id, title, is_public, created, resource_type) VALUES \
                 ({item}, 'Item', 1, '2026-01-01 00:00:00', 'Omeka\\Entity\\Item'), \
                 ({file}, 'File', 1, '2026-01-01 00:00:00', 'Omeka\\Entity\\Media'); \
                 INSERT INTO item (id) VALUES ({item}); \
                 INSERT INTO media (id, item_id, ingester, renderer, media_type, storage_id, \
                 extension, has_original, has_thumbnails, position) VALUES ({file}, {item}, \
                 'upload', 'file', 'image/jpeg', 'stored{item}', 'jpg', 1, 1, 1); \
                 INSERT INTO site_block_attachment (block_id, item_id, media_id, caption, position) \
                 VALUES (701, {item}, {file}, '', 1), (702, {item}, {file}, '', 1)"
            ),
        )
        .await;
    }
}

/// The database can be on another machine, where each statement waits for the network.
#[tokio::test]
async fn more_pictures_cost_a_page_no_statement() {
    let _gate = GATE.lock().await;
    install_counter();
    let (pool, _) = site_pool().await;
    let app = router(pool.clone());
    page(&pool).await;
    let mut counts = Vec::new();
    for (items, last) in [(5001..=5002, 5002), (5003..=5010, 5010)] {
        add_pictures(&pool, items).await;
        STATEMENTS.store(0, Ordering::Relaxed);
        let answer = send(app.clone(), get(PAGE, false)).await;
        counts.push(STATEMENTS.load(Ordering::Relaxed));
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
        assert!(answer.body.contains(&format!("stored{last}")));
    }
    assert!(counts[0] > 0, "the counter saw no statement");
    assert_eq!(counts[0], counts[1], "statements for 2 and for 10 pictures");
}

/// A body with two media blocks that show these items, each with its picture.
fn body(first: &[i64], second: &[i64]) -> Value {
    let block = |items: &[i64]| {
        let attached: Vec<Value> = items
            .iter()
            .map(|item| json!({"o:item": {"o:id": item}, "o:media": {"o:id": item + 1000}}))
            .collect();
        json!({"o:layout": "media", "o:data": {}, "o:attachment": attached})
    };
    json!({"o:id": 700, "o:title": "Pictures", "o:slug": "pictures",
           "o:block": [block(first), block(second)]})
}

#[tokio::test]
async fn more_pictures_cost_a_save_and_a_preview_no_statement() {
    let _gate = GATE.lock().await;
    install_counter();
    let (pool, _) = site_pool().await;
    let app = router(pool.clone());
    page(&pool).await;
    add_pictures(&pool, 5001..=5010).await;
    let many = body(
        &[5001, 5002, 5003, 5004, 5005],
        &[5006, 5007, 5008, 5009, 5010],
    );
    // A save reads the pictures of all blocks together. A preview also draws each block.
    let one_block = body(&[5001, 5002], &[]);
    let both_blocks = body(&[5001], &[5002]);
    for (method, path, few) in [
        ("PUT", "/api/site_pages/700", one_block),
        ("POST", "/s/museum/preview", both_blocks),
    ] {
        let mut counts = Vec::new();
        // The first request also reads what the server then keeps.
        for body in [&few, &few, &many] {
            STATEMENTS.store(0, Ordering::Relaxed);
            let request = json_request(method, &append_key(path), &body.to_string());
            let answer = send(app.clone(), request).await;
            counts.push(STATEMENTS.load(Ordering::Relaxed));
            assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
        }
        assert!(counts[1] > 0, "the counter saw no statement");
        assert_eq!(counts[1], counts[2], "{path}: 2 and 10 pictures");
    }
}

/// A body with a gallery and a timeline of these items. Each second item names no picture, so the
/// gallery shows its main one.
fn romeka_body(items: RangeInclusive<i64>) -> Value {
    let block = |name: &str, settings: Value| {
        json!({"o:layout": "html", "o:data": {},
               "o:layout_data": {"romeka": {"block": name, "v": 2, "settings": settings}}})
    };
    let pictures: Vec<Value> = items
        .clone()
        .map(|item| match item % 2 {
            0 => json!({"item": item}),
            _ => json!({"item": item, "media": item + 1000}),
        })
        .collect();
    let items: Vec<i64> = items.collect();
    json!({"o:id": 700, "o:title": "Pictures", "o:slug": "pictures", "o:block": [
        block("gallery", json!({"source": "media", "media": pictures})),
        block("timeline", json!({"source": "items", "items": items, "property": "dcterms:title"})),
    ]})
}

#[tokio::test]
async fn more_pictures_cost_a_gallery_and_a_timeline_no_statement() {
    let _gate = GATE.lock().await;
    install_counter();
    let (pool, _) = site_pool().await;
    let app = router(pool.clone());
    page(&pool).await;
    add_pictures(&pool, 5001..=5010).await;
    let mut counts = Vec::new();
    // The first round also reads what the server then keeps.
    for last in [5002, 5002, 5010] {
        let body = romeka_body(5001..=last).to_string();
        let mut round = Vec::new();
        for request in [
            json_request("PUT", &append_key("/api/site_pages/700"), &body),
            json_request("POST", &append_key("/s/museum/preview"), &body),
            get(PAGE, false),
        ] {
            STATEMENTS.store(0, Ordering::Relaxed);
            let answer = send(app.clone(), request).await;
            round.push(STATEMENTS.load(Ordering::Relaxed));
            assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
            assert!(answer.body.contains(&format!("stored{last}")));
        }
        counts.push(round);
    }
    assert!(counts[1][0] > 0, "the counter saw no statement");
    assert_eq!(
        counts[1], counts[2],
        "save, preview and view: 2 and 10 pictures"
    );
}
