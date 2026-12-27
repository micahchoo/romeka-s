//! Port of `application/src/Job/IndexFulltextSearch.php`.
//!
//! Drops the rows of `fulltext_search` whose record is gone, then writes the row
//! of every record again, over the old one. The index is never empty meanwhile, and
//! a job that stops part way leaves the later rows with the words they had. Upstream
//! empties the table first. It indexes the adapters that implement
//! `FulltextSearchableInterface` and skips generic resources and value
//! annotations; at the frozen SHA those adapters are items, item sets, media
//! and site pages. Each page is 100 rows, and `shouldStop` is checked per page.
//!
//! The rows are the ones a save writes: both go through [`FulltextRepo`].

use async_trait::async_trait;

use omeka_api::write::block_carrier::html_is_made;
use omeka_db::repos::{FulltextRepo, ItemRepo, ItemSetRepo, MediaRepo, Paging, SiteRepo};
use omeka_db::rows::ImportResource;
use omeka_db::with_db;

use super::{Job, JobContext, JobError};

/// Upstream pages at `per_page => 100`.
const PAGE_SIZE: usize = 100;

/// The resource types this job indexes, besides the site pages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Searchable {
    Items,
    ItemSets,
    Media,
}

/// `Omeka\Job\IndexFulltextSearch`.
pub struct IndexFulltextSearch;

#[async_trait]
impl Job for IndexFulltextSearch {
    fn class(&self) -> &'static str {
        "Omeka\\Job\\IndexFulltextSearch"
    }

    async fn perform(&self, context: &JobContext<'_>) -> Result<(), JobError> {
        with_db!(context.pool, |db| FulltextRepo::new(db).delete_gone().await)?;
        for kind in [Searchable::Items, Searchable::ItemSets, Searchable::Media] {
            index_kind(context, kind).await?;
        }
        index_site_pages(context).await
    }
}

async fn index_site_pages(context: &JobContext<'_>) -> Result<(), JobError> {
    let pages = with_db!(context.pool, |db| SiteRepo::new(db).list_all_pages().await)?;
    for chunk in pages.chunks(PAGE_SIZE) {
        if context.should_stop().await? {
            return Ok(());
        }
        for page in chunk {
            with_db!(context.pool, |db| FulltextRepo::new(db)
                .index_page(page.id, html_is_made)
                .await)?;
        }
    }
    Ok(())
}

async fn index_kind(context: &JobContext<'_>, kind: Searchable) -> Result<(), JobError> {
    let mut offset = 0i64;
    loop {
        if context.should_stop().await? {
            return Ok(());
        }
        let paging = Paging::new(PAGE_SIZE as i64, offset);
        let targets = fetch_page(context, kind, &paging).await?;
        if targets.is_empty() {
            return Ok(());
        }
        for target in targets {
            with_db!(context.pool, |db| FulltextRepo::new(db).index(target).await)?;
        }
        offset += PAGE_SIZE as i64;
    }
}

async fn fetch_page(
    context: &JobContext<'_>,
    kind: Searchable,
    paging: &Paging,
) -> Result<Vec<ImportResource>, JobError> {
    Ok(match kind {
        Searchable::Items => with_db!(context.pool, |db| ItemRepo::new(db)
            .list(&Default::default(), paging)
            .await)?
        .into_iter()
        .map(|row| ImportResource::Item(row.id()))
        .collect(),
        Searchable::ItemSets => with_db!(context.pool, |db| ItemSetRepo::new(db)
            .list(&Default::default(), paging)
            .await)?
        .into_iter()
        .map(|row| ImportResource::ItemSet(row.id()))
        .collect(),
        Searchable::Media => with_db!(context.pool, |db| MediaRepo::new(db)
            .list(&Default::default(), paging)
            .await)?
        .into_iter()
        .map(|row| ImportResource::Media(row.id()))
        .collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::Runner;
    use crate::testing::{compose, seeded_db};
    use omeka_db::repos::ValueRepo;
    use omeka_db::rows::{NewItem, NewItemSet, NewResource, NewValue};

    /// Wherever a rebuild ends, what was found before is still found.
    #[tokio::test]
    async fn a_rebuild_that_is_cut_short_leaves_every_record_in_the_index() {
        let db = seeded_db().await;
        let mut items = Vec::new();
        for title in ["A painting", "A drawing"] {
            let resource = NewResource {
                title: Some(title.to_string()),
                ..NewResource::default()
            };
            let item = ItemRepo::new(&db.pool)
                .create(&NewItem {
                    resource,
                    primary_media_id: None,
                })
                .await
                .unwrap();
            items.push(item.resource.id);
        }
        let first = compose(&db.db_pool, &IndexFulltextSearch, serde_json::json!({})).await;
        Runner::new(&db.db_pool).run(first).await.expect("run");

        let cut = compose(&db.db_pool, &IndexFulltextSearch, serde_json::json!({})).await;
        sqlx::query("UPDATE job SET status = 'stopping' WHERE id = ?")
            .bind(i64::try_from(cut.0).unwrap())
            .execute(&db.pool)
            .await
            .unwrap();
        let context = JobContext {
            pool: &db.db_pool,
            job_id: cut,
            args: &serde_json::json!({}),
            env: &crate::jobs::JobEnv::default(),
        };
        IndexFulltextSearch.perform(&context).await.expect("cut");

        let rows = FulltextRepo::new(&db.pool).list().await.unwrap();
        let found: Vec<_> = rows.iter().map(|row| row.id).collect();
        assert_eq!(found, items);
    }

    #[tokio::test]
    async fn index_fulltext_search_rows_per_resource_type() {
        let db = seeded_db().await;
        let item = ItemRepo::new(&db.pool)
            .create(&NewItem {
                resource: NewResource {
                    title: Some("A painting".to_string()),
                    ..NewResource::default()
                },
                primary_media_id: None,
            })
            .await
            .unwrap();
        let description = crate::terms::resolve_property(&db.db_pool, "dcterms:description")
            .await
            .unwrap();
        ValueRepo::new(&db.pool)
            .create(&NewValue {
                resource_id: item.resource.id,
                property_id: description,
                value_resource_id: None,
                value_annotation_id: None,
                r#type: "literal".to_string(),
                lang: None,
                value: Some("Oil on canvas".to_string()),
                uri: None,
                is_public: true,
            })
            .await
            .unwrap();
        // A private value must not enter the index text.
        ValueRepo::new(&db.pool)
            .create(&NewValue {
                resource_id: item.resource.id,
                property_id: description,
                value_resource_id: None,
                value_annotation_id: None,
                r#type: "literal".to_string(),
                lang: None,
                value: Some("secret".to_string()),
                uri: None,
                is_public: false,
            })
            .await
            .unwrap();
        ItemSetRepo::new(&db.pool)
            .create(&NewItemSet {
                resource: NewResource {
                    title: Some("A set".to_string()),
                    ..NewResource::default()
                },
                is_open: false,
            })
            .await
            .unwrap();

        let job_id = compose(&db.db_pool, &IndexFulltextSearch, serde_json::json!({})).await;
        Runner::new(&db.db_pool).run(job_id).await.expect("run");

        let rows = FulltextRepo::new(&db.pool).list().await.unwrap();
        assert_eq!(rows.len(), 2, "one row per indexed resource");
        assert_eq!(rows[0].resource, "item_sets");
        assert_eq!(rows[1].resource, "items");
        assert_eq!(rows[1].title.as_deref(), Some("A painting"));
        let text = rows[1].text.as_deref().unwrap();
        assert!(text.contains("Oil on canvas"), "text was {text:?}");
        assert!(!text.contains("secret"), "private value leaked: {text:?}");
        assert_eq!(
            omeka_db::repos::JobRepo::new(&db.pool)
                .status(job_id)
                .await
                .unwrap()
                .as_deref(),
            Some("completed")
        );
    }
}
