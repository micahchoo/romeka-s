//! What a change of a site's items costs, most of it under the write lock. Its own test binary,
//! because the statement counter is process-wide.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};

use common::{append_key, json_request, seeded_pool, send};
use omeka_db::repos::{ItemRepo, SiteRepo};
use omeka_db::rows::{NewItem, NewSite};
use serde_json::json;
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

/// Every other save waits for the change, so a further item costs it its history entry and its
/// date, and no read.
#[tokio::test]
async fn a_further_item_costs_a_change_two_statements() {
    tracing::subscriber::set_global_default(tracing_subscriber::registry().with(QueryCounter))
        .unwrap();
    let (pool, _) = seeded_pool().await;
    let app = common::router(pool.clone());
    let site = NewSite {
        slug: "gallery".to_string(),
        title: "Gallery".to_string(),
        ..NewSite::default()
    };
    let site = SiteRepo::new(&pool).create(&site).await.unwrap().id;
    let mut items = Vec::new();
    for _ in 0..61 {
        let item = ItemRepo::new(&pool).create(&NewItem::default()).await;
        items.push(item.unwrap().id().0);
    }
    let uri = append_key(&format!("/api/sites/{}/items", site.0));
    let statements = async |action: &str, items: &[u64]| {
        QUERIES.store(0, Ordering::Relaxed);
        let body = json!({ "action": action, "items": items }).to_string();
        let done = send(app.clone(), json_request("POST", &uri, &body)).await;
        assert_eq!(done.json()["matched"], items.len(), "{}", done.body);
        QUERIES.load(Ordering::Relaxed)
    };
    // The first request of a process reads what later ones keep.
    statements("add", &items[..1]).await;
    for action in ["add", "remove"] {
        let few = statements(action, &items[1..11]).await;
        assert!(few > 0, "the counter saw no query");
        let added = statements(action, &items[11..]).await - few;
        assert_eq!(added, 40 * 2, "statements for 40 more items");
    }
}
