//! What the files a site page's blocks attach cost to read. Its own test binary, because the
//! statement counter is process-wide.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::ops::RangeInclusive;
use std::sync::atomic::{AtomicU64, Ordering};

use axum::http::StatusCode;
use common::{get, router, send, site_pool};
use sqlx::SqlitePool;
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};

static STATEMENTS: AtomicU64 = AtomicU64::new(0);

struct Counter;

impl<S: tracing::Subscriber> Layer<S> for Counter {
    fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
        if event.metadata().target() == "sqlx::query" {
            STATEMENTS.fetch_add(1, Ordering::Relaxed);
        }
    }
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
    tracing::subscriber::set_global_default(tracing_subscriber::registry().with(Counter)).unwrap();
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
