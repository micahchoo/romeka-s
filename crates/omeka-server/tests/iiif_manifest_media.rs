//! The media of an item manifest: which ones each caller gets, in what order,
//! and what they cost in database queries.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::http::StatusCode;
use common::{VISIBILITY_PASSWORD, get, get_cookie, login_cookie, router, send, visibility_pool};
use omeka_db::ids::{ItemId, UserId};
use omeka_db::repos::{ItemRepo, MediaRepo};
use omeka_db::rows::{NewItem, NewMedia, NewResource};
use serde_json::json;
use sqlx::SqlitePool;
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};

/// Statements sqlx has reported, over the whole process.
static QUERIES: AtomicUsize = AtomicUsize::new(0);
/// The counter is process-wide, so the tests in this file run one at a time.
static GATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct QueryCounter;

impl<S: tracing::Subscriber> Layer<S> for QueryCounter {
    fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
        if event.metadata().target() == "sqlx::query" {
            QUERIES.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// A public item of `owner` with `count` media, `Leaf 0` first in id order. The positions run
/// the other way, so the item shows the highest number first. Leaf `private` is private. Each
/// is a remote IIIF image, which has a canvas with no stored file.
async fn album(pool: &SqlitePool, owner: UserId, count: usize, private: Option<usize>) -> ItemId {
    let item = ItemRepo::new(pool)
        .create(&NewItem {
            resource: NewResource {
                owner_id: Some(owner),
                is_public: true,
                ..NewResource::default()
            },
            primary_media_id: None,
        })
        .await
        .unwrap()
        .id();
    for index in 0..count {
        MediaRepo::new(pool)
            .create(&NewMedia {
                resource: NewResource {
                    owner_id: Some(owner),
                    title: Some(format!("Leaf {index}")),
                    is_public: private != Some(index),
                    ..NewResource::default()
                },
                item_id: item,
                ingester: "iiif".to_string(),
                renderer: "iiif".to_string(),
                data: Some(json!({
                    "id": format!("https://images.example/{index}"),
                    "width": 40,
                    "height": 30,
                })),
                position: Some(i64::try_from(count - index).unwrap()),
                ..NewMedia::default()
            })
            .await
            .unwrap();
    }
    item
}

/// The labels of an item manifest's canvases, in order.
async fn canvases(app: &Router, item: ItemId, cookie: Option<&str>) -> Vec<String> {
    let uri = format!("/iiif/3/item/{item}/manifest");
    let request = match cookie {
        Some(cookie) => get_cookie(&uri, cookie),
        None => get(&uri, false),
    };
    let answer = send(app.clone(), request).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    answer.json()["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|canvas| canvas["label"]["none"][0].as_str().unwrap().to_string())
        .collect()
}

/// `Leaf <count - 1>` down to `Leaf 0`, without `missing`.
fn leaves(count: usize, missing: Option<usize>) -> Vec<String> {
    (0..count)
        .rev()
        .filter(|index| Some(*index) != missing)
        .map(|index| format!("Leaf {index}"))
        .collect()
}

/// An item with more media than one API page has a canvas for each, in the item's own order,
/// and a private one only for a caller who may see it. The owner is an author, so the owner
/// rule is read apart from `view-all`.
#[tokio::test]
async fn a_manifest_has_every_media_the_caller_may_see_in_the_items_order() {
    let _gate = GATE.lock().await;
    let (pool, seed) = visibility_pool().await;
    let item = album(&pool, seed.owner, 60, Some(7)).await;
    let app = router(pool);

    assert_eq!(canvases(&app, item, None).await, leaves(60, Some(7)));
    let viewer = login_cookie(app.clone(), seed.viewer_email, VISIBILITY_PASSWORD).await;
    assert_eq!(
        canvases(&app, item, Some(&viewer)).await,
        leaves(60, Some(7))
    );
    let owner = login_cookie(app.clone(), seed.owner_email, VISIBILITY_PASSWORD).await;
    assert_eq!(canvases(&app, item, Some(&owner)).await, leaves(60, None));
}

/// A manifest reads its media's documents together. The one query each further media still
/// costs is the note count's own read of its row.
#[tokio::test]
async fn a_further_media_costs_a_manifest_at_most_one_query() {
    let _gate = GATE.lock().await;
    // sqlx reports from its own worker thread, which only a global subscriber hears.
    tracing::subscriber::set_global_default(tracing_subscriber::registry().with(QueryCounter))
        .unwrap();
    let (pool, seed) = visibility_pool().await;
    let few = album(&pool, seed.owner, 2, None).await;
    let many = album(&pool, seed.owner, 40, None).await;
    let app = router(pool);

    let mut counts = Vec::new();
    for (item, media) in [(few, 2), (many, 40)] {
        QUERIES.store(0, Ordering::Relaxed);
        assert_eq!(canvases(&app, item, None).await.len(), media);
        counts.push(QUERIES.load(Ordering::Relaxed));
    }
    assert!(counts[0] > 0, "the counter saw no query");
    let added = counts[1] - counts[0];
    assert!(added <= 38, "38 more media ran {added} more queries");
}
