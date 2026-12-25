//! What the search index of an item with files costs a save. Its own test binary, because the
//! statement counter is process-wide.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::http::StatusCode;
use common::{append_key, json_request, router, seeded_pool, send};
use omeka_db::ids::ItemId;
use omeka_db::repos::{ItemRepo, MediaRepo, ValueRepo};
use omeka_db::rows::{NewItem, NewMedia, NewResource, ValueContent};
use serde_json::json;
use sqlx::SqlitePool;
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

/// An item with `count` html files, `word0` first.
async fn item(pool: &SqlitePool, count: usize) -> ItemId {
    let item = ItemRepo::new(pool)
        .create(&NewItem::default())
        .await
        .unwrap()
        .id();
    for index in 0..count {
        MediaRepo::new(pool)
            .create(&NewMedia {
                item_id: item,
                ingester: "html".to_string(),
                renderer: "html".to_string(),
                data: Some(json!({ "html": format!("<p>word{index} &amp; more</p>") })),
                position: Some(i64::try_from(index).unwrap()),
                ..NewMedia::default()
            })
            .await
            .unwrap();
    }
    item
}

/// An item whose title property links to `count` other items.
async fn linking(pool: &SqlitePool, count: usize) -> ItemId {
    let title: i64 = sqlx::query_scalar("SELECT id FROM property WHERE local_name = 'title'")
        .fetch_one(pool)
        .await
        .unwrap();
    let named = |name: String| NewItem {
        resource: NewResource {
            title: Some(name),
            ..NewResource::default()
        },
        primary_media_id: None,
    };
    let items = ItemRepo::new(pool);
    let item = items.create(&named("linking".into())).await.unwrap().id();
    for index in 0..count {
        let linked = items.create(&named(format!("linked{index}"))).await;
        let link = ValueContent {
            r#type: "resource:item".to_string(),
            value: None,
            value_resource_id: Some(linked.unwrap().resource.id),
            ..ValueContent::literal((title as u64).into(), "")
        };
        let values = ValueRepo::new(pool);
        values.create(&link.on(item.as_resource())).await.unwrap();
    }
    item
}

/// Save the item, and count the statements of the whole request.
async fn save(app: &Router, item: ItemId) -> usize {
    QUERIES.store(0, Ordering::Relaxed);
    let uri = append_key(&format!("/api/items/{item}"));
    let answer = send(
        app.clone(),
        json_request("PATCH", &uri, r#"{"o:is_public":true}"#),
    )
    .await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    QUERIES.load(Ordering::Relaxed)
}

/// A save writes the text of every html file to the item's index row, and each further file
/// costs it one query, the read of the file's values. The titles of the records it links to are
/// one query together.
#[tokio::test]
async fn a_further_file_costs_a_save_one_query_and_a_further_link_none() {
    tracing::subscriber::set_global_default(tracing_subscriber::registry().with(QueryCounter))
        .unwrap();
    let (pool, _) = seeded_pool().await;
    let few = item(&pool, 2).await;
    let many = item(&pool, 22).await;
    let app = router(pool.clone());

    let base = save(&app, few).await;
    assert!(base > 0, "the counter saw no query");
    let added = save(&app, many).await - base;
    assert!(added <= 20, "20 more files ran {added} more queries");

    let one = linking(&pool, 1).await;
    let more = linking(&pool, 21).await;
    let base = save(&app, one).await;
    assert_eq!(save(&app, more).await, base, "20 more links");

    let text: String =
        sqlx::query_scalar("SELECT text FROM fulltext_search WHERE id = ? AND resource = 'items'")
            .bind(i64::try_from(few.0).unwrap())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(text, "word0 & more\nword1 & more");
}
