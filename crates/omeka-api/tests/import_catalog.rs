//! The item sets of the existing items an import matches against, and what they cost to read.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::atomic::{AtomicUsize, Ordering};

use log::LevelFilter;
use omeka_api::import::catalog::Catalog;
use omeka_api::import::catalog_load::{self, Owners};
use omeka_api::import::plan::{ImportPlan, MatchKey, default_plan};
use omeka_db::ids::{ImportId, ItemId, ItemSetId};
use omeka_db::migrate;
use omeka_db::repos::{ImportRepo, ImportResourceRepo, ItemRepo, ItemSetRepo};
use omeka_db::rows::{
    ImportChange, ImportTarget, NewImport, NewImportResource, NewItem, NewItemSet, NewResource,
};
use omeka_media::validation::FileValidation;
use serde_json::json;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::{ConnectOptions, SqlitePool};

static QUERIES: AtomicUsize = AtomicUsize::new(0);
static COUNTER: QueryCounter = QueryCounter;

struct QueryCounter;

impl log::Log for QueryCounter {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.target() == "sqlx::query"
    }

    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata()) {
            QUERIES.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn flush(&self) {}
}

async fn set(pool: &SqlitePool, is_public: bool) -> ItemSetId {
    ItemSetRepo::new(pool)
        .create(&NewItemSet {
            resource: NewResource {
                is_public,
                ..NewResource::default()
            },
            is_open: true,
        })
        .await
        .unwrap()
        .id()
}

async fn item(pool: &SqlitePool, sets: &[ItemSetId]) -> ItemId {
    let repo = ItemRepo::new(pool);
    let id = repo.create(&NewItem::default()).await.unwrap().id();
    for set in sets {
        repo.add_to_item_set(id, *set).await.unwrap();
    }
    id
}

/// The catalog, and the statements its read ran.
async fn load(pool: &SqlitePool, import: ImportId, plan: &ImportPlan) -> (Catalog, usize) {
    QUERIES.store(0, Ordering::Relaxed);
    let catalog = catalog_load::load(
        pool,
        import,
        plan,
        Owners::Anyone,
        FileValidation::default(),
    )
    .await
    .unwrap();
    (catalog, QUERIES.load(Ordering::Relaxed))
}

fn raw(id: u64) -> i64 {
    i64::try_from(id).unwrap()
}

/// An item keeps each of its sets, private ones too. What the same import created is left out,
/// a set as well as an item, and one more set costs no more statements.
#[tokio::test]
async fn an_existing_item_has_its_sets_without_the_ones_this_import_made() {
    log::set_logger(&COUNTER).unwrap();
    log::set_max_level(LevelFilter::Debug);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .in_memory(true)
                .foreign_keys(true)
                .log_statements(LevelFilter::Debug),
        )
        .await
        .unwrap();
    migrate(&pool).await.unwrap();
    let mut plan = default_plan(vec![]).unwrap();
    plan.action.match_by.item.key = MatchKey::InternalId;
    let import = ImportRepo::new(&pool)
        .create_draft(&NewImport {
            owner_id: None,
            sources: json!([]),
            plan: json!({}),
            copied_from: None,
        })
        .await
        .unwrap()
        .id;
    let (open, hidden, own) = (
        set(&pool, true).await,
        set(&pool, false).await,
        set(&pool, true).await,
    );
    let both = item(&pool, &[hidden, open, own]).await;
    let one = item(&pool, &[hidden]).await;
    let none = item(&pool, &[]).await;
    let made = item(&pool, &[open]).await;
    for target in [ImportTarget::ItemSet(own), ImportTarget::Item(made)] {
        ImportResourceRepo::record(
            &pool,
            import,
            &NewImportResource {
                target,
                record: format!("{target:?}"),
                change: ImportChange::Created,
            },
        )
        .await
        .unwrap();
    }

    let (catalog, few) = load(&pool, import, &plan).await;
    let items: Vec<(i64, Vec<i64>)> = catalog
        .items
        .iter()
        .map(|item| (item.id, item.sets.clone()))
        .collect();
    let (open, hidden) = (raw(open.0), raw(hidden.0));
    assert_eq!(
        items,
        [
            (raw(both.0), vec![open, hidden]),
            (raw(one.0), vec![hidden]),
            (raw(none.0), vec![]),
        ]
    );

    for _ in 0..10 {
        let more = set(&pool, true).await;
        item(&pool, &[more]).await;
    }
    let (_, many) = load(&pool, import, &plan).await;
    assert!(few > 0, "the counter saw no query");
    assert_eq!(few, many, "ten more sets cost more statements");
}
