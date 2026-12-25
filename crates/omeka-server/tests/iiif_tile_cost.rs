//! What keeping a tile costs the database. Its own test binary, because the
//! statement counter is process-wide.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;
mod iiif_fixture;

use std::sync::atomic::{AtomicUsize, Ordering};

use axum::http::StatusCode;
use iiif_fixture::{get, iiif_seed, send_bytes};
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

/// A new tile asks once more whether its picture is still there. A stored one, and
/// an answer that is not stored, do not.
#[tokio::test]
async fn a_new_tile_costs_one_query_more_than_any_other_answer() {
    tracing::subscriber::set_global_default(tracing_subscriber::registry().with(QueryCounter))
        .unwrap();
    let seed = iiif_seed().await;
    let ask = async |answer: &str| {
        QUERIES.store(0, Ordering::Relaxed);
        let uri = format!("/iiif/image/3/{}/{answer}/0/default.jpg", seed.media);
        let answer = send_bytes(seed.app.clone(), get(&uri)).await;
        assert_eq!(answer.status, StatusCode::OK);
        QUERIES.load(Ordering::Relaxed)
    };
    ask("0,0,512,512/512,512").await;
    let new = ask("512,0,512,512/512,512").await;
    let stored = ask("512,0,512,512/512,512").await;
    let passing = ask("10,10,512,512/512,512").await;
    assert!(stored > 0, "the counter works");
    assert_eq!((new, passing), (stored + 1, stored));
}
