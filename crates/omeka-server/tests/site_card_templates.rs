//! How often a list of cards reads the template its items share. Its own test binary, because
//! the statement counter is process-wide.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::fmt;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::http::StatusCode;
use common::{get, router, send, visibility_pool};
use omeka_db::ids::{SiteId, TemplateId};
use omeka_db::repos::{ItemRepo, TemplateRepo};
use omeka_db::rows::{NewItem, NewResource, NewTemplate};
use tracing::field::{Field, Visit};
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};

static READS: AtomicUsize = AtomicUsize::new(0);

struct TemplateReads;

struct NamesTheTable(bool);

impl Visit for NamesTheTable {
    fn record_debug(&mut self, _: &Field, value: &dyn fmt::Debug) {
        self.0 |= format!("{value:?}").contains("FROM resource_template_property");
    }
}

impl<S: tracing::Subscriber> Layer<S> for TemplateReads {
    fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
        if event.metadata().target() == "sqlx::query" {
            let mut seen = NamesTheTable(false);
            event.record(&mut seen);
            READS.fetch_add(usize::from(seen.0), Ordering::Relaxed);
        }
    }
}

#[tokio::test]
async fn a_browse_reads_each_template_once() {
    tracing::subscriber::set_global_default(tracing_subscriber::registry().with(TemplateReads))
        .unwrap();
    let (pool, vis) = visibility_pool().await;
    let mut templates: Vec<TemplateId> = Vec::new();
    for label in ["Photograph", "Letter"] {
        let new = NewTemplate {
            label: label.to_string(),
            owner_id: None,
            resource_class_id: None,
            title_property_id: None,
            description_property_id: None,
        };
        templates.push(TemplateRepo::new(&pool).create(&new).await.unwrap().id);
    }
    for index in 0..12 {
        let item = ItemRepo::new(&pool)
            .create(&NewItem {
                resource: NewResource {
                    title: Some(format!("Card {index}")),
                    is_public: true,
                    resource_template_id: Some(templates[index % 2]),
                    ..NewResource::default()
                },
                primary_media_id: None,
            })
            .await
            .unwrap();
        ItemRepo::new(&pool)
            .add_to_site(item.id(), SiteId(vis.public_site))
            .await
            .unwrap();
    }

    let app = router(pool);
    READS.store(0, Ordering::Relaxed);
    let answer = send(app, get("/s/vis-pub/item", false)).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    for index in 0..12 {
        assert!(answer.body.contains(&format!("Card {index}")), "{index}");
    }
    assert_eq!(READS.load(Ordering::Relaxed), 2, "two templates, 12 cards");
}
