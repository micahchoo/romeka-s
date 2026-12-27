//! `Module::saveFulltext` and `::deleteFulltext`: keep the `fulltext_search`
//! index in step with a write.
//!
//! `IndexFulltextSearch` rebuilds the whole index in one pass; upstream also
//! updates one resource on every `api.create.post`, `api.update.post` and
//! `api.delete.post`, which is what makes a freshly written resource findable.
//! This module is that second half for the pages of a site, for the item of a
//! file, and for a delete. A save of a record writes its own row with the
//! record. The row itself is built in `omeka-db` (`repos/import_index.rs`), for
//! this writer and every other.
//!
//! A media delete re-saves the item, because the item's text included that
//! media (`Module::deleteFulltextMedia`).

use omeka_db::ids::{ItemId, ItemSetId, MediaId, PageId, ResourceId};
use omeka_db::repos::FulltextRepo;
use omeka_db::rows::ImportResource;
use omeka_db::with_db;

use crate::errors::ApiError;
use crate::read::{Api, db_error};
use crate::write::block_carrier::html_is_made;

/// Write or refresh the index row for one resource. The resource names are the
/// ones `FulltextSearchableInterface` covers at this SHA: `ItemAdapter`,
/// `ItemSetAdapter`, `MediaAdapter` and `SitePageAdapter`. Another name, or a
/// row that is gone, writes nothing.
pub async fn reindex(api: &Api<'_>, resource: &str, id: ResourceId) -> Result<(), ApiError> {
    let target = match resource {
        "items" => ImportResource::Item(ItemId(id.0)),
        "item_sets" => ImportResource::ItemSet(ItemSetId(id.0)),
        "media" => ImportResource::Media(MediaId(id.0)),
        "site_pages" => {
            return with_db!(api.pool(), |db| FulltextRepo::new(db)
                .index_page(PageId(id.0), html_is_made)
                .await)
            .map_err(db_error);
        }
        _ => return Ok(()),
    };
    with_db!(api.pool(), |db| FulltextRepo::new(db).index(target).await).map_err(db_error)
}

/// Drop the index row for one resource.
pub async fn remove(api: &Api<'_>, resource: &str, id: ResourceId) -> Result<(), ApiError> {
    with_db!(api.pool(), |db| FulltextRepo::new(db)
        .delete(id, resource)
        .await)
    .map_err(db_error)?;
    Ok(())
}
