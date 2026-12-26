//! What a list of cards reads from the database. Its own test binary, because the statement
//! counter is process-wide.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::fmt;
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};

use axum::Router;
use axum::http::StatusCode;
use common::{get, router, send, visibility_pool};
use omeka_db::ids::{ItemId, PropertyId, ResourceId, SiteId};
use omeka_db::repos::{ItemRepo, MediaRepo, ValueRepo};
use omeka_db::rows::{NewItem, NewMedia, NewResource, NewValue};
use sqlx::SqlitePool;
use tracing::field::{Field, Visit};
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};

static STATEMENTS: AtomicU64 = AtomicU64::new(0);
static ROWS: AtomicU64 = AtomicU64::new(0);

struct Reads;

struct RowsReturned;

impl Visit for RowsReturned {
    fn record_debug(&mut self, _: &Field, _: &dyn fmt::Debug) {}

    fn record_u64(&mut self, field: &Field, value: u64) {
        if field.name() == "rows_returned" {
            ROWS.fetch_add(value, Ordering::Relaxed);
        }
    }
}

impl<S: tracing::Subscriber> Layer<S> for Reads {
    fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
        if event.metadata().target() == "sqlx::query" {
            STATEMENTS.fetch_add(1, Ordering::Relaxed);
            event.record(&mut RowsReturned);
        }
    }
}

fn public(title: String) -> NewResource {
    NewResource {
        title: Some(title),
        is_public: true,
        ..NewResource::default()
    }
}

async fn item(pool: &SqlitePool, title: String) -> ItemId {
    let new = NewItem {
        resource: public(title),
        primary_media_id: None,
    };
    ItemRepo::new(pool).create(&new).await.unwrap().id()
}

async fn add_files(pool: &SqlitePool, item: ItemId, number: usize) {
    for _ in 0..number {
        let new = NewMedia {
            resource: public("Page".to_string()),
            item_id: item,
            ingester: "upload".to_string(),
            renderer: "file".to_string(),
            data: None,
            source: None,
            media_type: Some("image/jpeg".to_string()),
            storage_id: None,
            extension: None,
            sha256: None,
            size: None,
            has_original: false,
            has_thumbnails: false,
            position: None,
            lang: None,
            alt_text: None,
        };
        MediaRepo::new(pool).create(&new).await.unwrap();
    }
}

/// Items of the site, each with two files and a link to a record of its own.
async fn add_cards(pool: &SqlitePool, site: SiteId, numbers: Range<usize>) -> Vec<ItemId> {
    let property: i64 = sqlx::query_scalar("SELECT id FROM property ORDER BY id LIMIT 1")
        .fetch_one(pool)
        .await
        .unwrap();
    let property = PropertyId(u64::try_from(property).unwrap());
    let mut cards = Vec::new();
    for number in numbers {
        let linked: ResourceId = item(pool, format!("Linked {number}")).await.as_resource();
        let card = item(pool, format!("Card {number}")).await;
        ItemRepo::new(pool).add_to_site(card, site).await.unwrap();
        add_files(pool, card, 2).await;
        let new = NewValue {
            resource_id: card.as_resource(),
            property_id: property,
            value_resource_id: Some(linked),
            value_annotation_id: None,
            r#type: "resource:item".to_string(),
            lang: None,
            value: None,
            uri: None,
            is_public: true,
        };
        ValueRepo::new(pool).create(&new).await.unwrap();
        cards.push(card);
    }
    cards
}

/// The statements a visitor's item list runs, and the rows these answer.
async fn browse(app: &Router, last_card: usize) -> (u64, u64) {
    STATEMENTS.store(0, Ordering::Relaxed);
    ROWS.store(0, Ordering::Relaxed);
    let answer = send(app.clone(), get("/s/vis-pub/item", false)).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    assert!(answer.body.contains(&format!("Card {last_card}")));
    (
        STATEMENTS.load(Ordering::Relaxed),
        ROWS.load(Ordering::Relaxed),
    )
}

/// The database can be on another machine, where each statement waits for the network.
#[tokio::test]
async fn a_list_reads_its_cards_together() {
    tracing::subscriber::set_global_default(tracing_subscriber::registry().with(Reads)).unwrap();
    let (pool, vis) = visibility_pool().await;
    let site = SiteId(vis.public_site);
    let app = router(pool.clone());

    let cards = add_cards(&pool, site, 0..4).await;
    let (few, _) = browse(&app, 3).await;
    add_cards(&pool, site, 4..20).await;
    let (many, rows) = browse(&app, 19).await;
    assert!(few > 0, "the counter saw no statement");
    assert_eq!(few, many, "statements for a list of 5 cards and one of 21");

    // An album can hold thousands of files, and its card shows one.
    add_files(&pool, cards[0], 40).await;
    let (_, with_album) = browse(&app, 19).await;
    assert_eq!(rows, with_album, "rows read before and after 40 more files");
}
