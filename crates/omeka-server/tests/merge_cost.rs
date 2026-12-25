//! What a merge of spellings costs, most of it under the write lock. Its own test binary, because
//! the statement counter is process-wide.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;
mod tag_fixtures;

use std::sync::atomic::{AtomicUsize, Ordering};

use omeka_db::repos::{ItemRepo, MediaRepo, ValueRepo};
use omeka_db::rows::{NewItem, NewMedia, ValueContent};
use serde_json::json;
use tag_fixtures::{Archive, archive, post};
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};

static QUERIES: AtomicUsize = AtomicUsize::new(0);

struct QueryCounter;

impl<S: tracing::Subscriber> Layer<S> for QueryCounter {
    fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
        if event.metadata().target() == "sqlx::query" {
            QUERIES.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Merge `word` on `items` new items of `files` files each, and count the statements.
async fn merge(archive: &Archive, word: &str, items: usize, files: usize) -> usize {
    let pool = &archive.pool;
    let values = ValueRepo::new(pool);
    for _ in 0..items {
        let item = ItemRepo::new(pool).create(&NewItem::default()).await;
        let item = item.unwrap().id();
        let tag = ValueContent::literal(archive.subject, word);
        values.create(&tag.on(item.as_resource())).await.unwrap();
        for _ in 0..files {
            let new = NewMedia {
                item_id: item,
                ingester: "upload".to_string(),
                renderer: "file".to_string(),
                ..NewMedia::default()
            };
            let media = MediaRepo::new(pool).create(&new).await.unwrap();
            let place = ValueContent::literal(archive.spatial, "Bantry");
            values.create(&place.on(media.resource.id)).await.unwrap();
        }
    }
    QUERIES.store(0, Ordering::Relaxed);
    let body = json!({ "from": [word], "to": "Cork" });
    let merged = post(pool, "/api/tags/merge", &body).await;
    assert_eq!(merged.json(), json!({ "changed": items, "skipped": 0 }));
    QUERIES.load(Ordering::Relaxed)
}

/// Every other save waits for a merge, so a further record costs it six statements (its value, its
/// title, its history, its search row and the two reads that row needs) and a further file none.
#[tokio::test]
async fn a_further_record_costs_a_merge_six_statements_and_a_further_file_none() {
    tracing::subscriber::set_global_default(tracing_subscriber::registry().with(QueryCounter))
        .unwrap();
    let archive = archive().await;

    // The first request of a process reads what later ones keep.
    merge(&archive, "first", 1, 0).await;

    let few = merge(&archive, "one", 10, 1).await;
    assert!(few > 0, "the counter saw no query");
    let added = merge(&archive, "two", 60, 1).await - few;
    assert!(added <= 50 * 6, "50 more records ran {added} more");
    let files = merge(&archive, "three", 10, 21).await;
    assert_eq!(files, few, "20 more files for each record");
}
