//! The list window read straight from SQL.
//!
//! `search_items` loaded every row the filter matched and sliced the page in
//! memory (`params::sorted_page`). The perf harness measured that as about half
//! the list endpoint's endpoint work at 200 items: 200 rows fetched and parsed
//! for a 25-row page. Upstream runs the same two reads:
//! `AbstractAdapter::search` counts the filter and then selects the page.
//! `ItemRepo::window` does both in one statement, so the page's query count
//! does not grow.
//!
//! The window is read in SQL only when the request's filter is one
//! [`ItemWindow`] carries: the [`ItemFilter`] fields, `item_set_id`, the
//! caller's visibility, the `id` order in either direction, and no fulltext.
//! Everything else keeps the in-memory path, which stays the documented
//! fallback in [`super::params::sorted_page`]. `tests/list_window.rs` runs both
//! paths over the same seeded database and asserts they answer the same page
//! and the same total for every filter shape the fast path accepts.
//!
//! `search_media` reads its page the same way through `MediaRepo::window`
//! (`tests/media_window.rs`).

use omeka_db::repos::{
    ItemFilter, ItemRepo, ItemWindow, MediaFilter, MediaPage, MediaRepo, WorkFilters,
};
use omeka_db::rows::ItemRow;
use omeka_db::with_db;

use super::order::ResourceSort;
use super::paging::Limit;
use super::query::{SearchQuery, media_visibility};
use super::{Api, db_error};
use crate::errors::ApiError;

/// A page read from SQL: the total the filter matches and the window's rows.
pub(crate) struct ListPage {
    pub total: i64,
    pub rows: Vec<ItemRow>,
}

/// Whether SQL can order and cut this request's page.
///
/// A window that applies no `LIMIT` keeps the in-memory path, which reads every
/// row and slices it without a `LIMIT` of its own. So does a negative `limit` or
/// `offset`, which the slice clamps to zero: SQLite reads `LIMIT -1` as every
/// row, and MySQL refuses it.
fn in_id_order(sort: &ResourceSort, limit: &Limit) -> bool {
    limit.max.is_some_and(|max| max >= 0)
        && limit.offset >= 0
        && sort.key == ResourceSort::ID_ASCENDING.key
}

/// Whether this items request's filter is one the SQL window renders.
pub(crate) fn eligible(
    filter: &ItemFilter,
    search: &SearchQuery,
    sort: &ResourceSort,
    limit: &Limit,
) -> bool {
    in_id_order(sort, limit)
        && filter.item_set_id.is_none()
        && search.fulltext.is_none()
        && search.filter.value.is_empty()
        && search.filter.site_id.is_none()
        && search.filter.in_sites.is_none()
        && search.filter.has_media.is_none()
        && search.filter.has_media_kind.is_none()
        && search.filter.not_item_set_ids.is_empty()
        && search.filter.ids.is_none()
        && search.filter.work == WorkFilters::default()
}

/// Read the total and one window, as the caller may see them.
pub(crate) async fn read(
    api: &Api<'_>,
    filter: &ItemFilter,
    search: &SearchQuery,
    sort: &ResourceSort,
    limit: &Limit,
) -> Result<ListPage, ApiError> {
    let window = ItemWindow {
        ids: search.ids.clone(),
        filter: filter.clone(),
        item_set_ids: search.filter.item_set_ids.clone(),
        visibility: media_visibility(api.actor()),
        descending: sort.descending,
    };
    let page = with_db!(api.pool(), |db| ItemRepo::new(db)
        .window(&window, limit.max.unwrap_or(0), limit.offset)
        .await)
    .map_err(db_error)?;
    Ok(ListPage {
        total: page.total,
        rows: page.rows,
    })
}

/// Whether this media request's filter is one the SQL window renders: the
/// [`MediaFilter`] fields and `site_id`. `fixity` is whether the request names
/// a fixity result, which is read from a job's record and not from a table.
///
/// The item filters of [`SearchQuery`] do not count against it, because a media
/// list renders none of them on either path.
pub(crate) fn media_eligible(
    search: &SearchQuery,
    sort: &ResourceSort,
    limit: &Limit,
    fixity: bool,
) -> bool {
    in_id_order(sort, limit)
        && !fixity
        && search.fulltext.is_none()
        && search.ids.is_none()
        && search.filter.value.is_empty()
}

/// Read the total and one window of media, as the caller may see them:
/// `SearchQuery::parse` was given the caller's visibility.
pub(crate) async fn read_media(
    api: &Api<'_>,
    filter: &MediaFilter,
    search: &SearchQuery,
    sort: &ResourceSort,
    limit: &Limit,
) -> Result<MediaPage, ApiError> {
    with_db!(api.pool(), |db| MediaRepo::new(db)
        .window(
            filter,
            &search.filter,
            sort.descending,
            limit.max.unwrap_or(0),
            limit.offset
        )
        .await)
    .map_err(db_error)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use crate::read::order::{Column, Shelved, SortKey};

    fn no_sort() -> ResourceSort {
        ResourceSort::ID_ASCENDING
    }

    /// A limit that applies a `LIMIT`, which the SQL window needs.
    fn bounded() -> Limit {
        Limit {
            max: Some(25),
            offset: 0,
        }
    }

    #[test]
    fn an_unfiltered_default_request_is_eligible() {
        assert!(eligible(
            &ItemFilter::default(),
            &SearchQuery::default(),
            &no_sort(),
            &bounded()
        ));
    }

    #[test]
    fn the_id_order_is_eligible_in_both_directions() {
        let descending = ResourceSort {
            descending: true,
            ..ResourceSort::ID_ASCENDING
        };
        assert!(eligible(
            &ItemFilter::default(),
            &SearchQuery::default(),
            &descending,
            &bounded()
        ));
    }

    #[test]
    fn a_negative_limit_or_offset_is_not_eligible() {
        for (max, offset) in [(-1, 0), (25, -1)] {
            let limit = Limit {
                max: Some(max),
                offset,
            };
            assert!(!eligible(
                &ItemFilter::default(),
                &SearchQuery::default(),
                &no_sort(),
                &limit
            ));
        }
    }

    #[test]
    fn a_fulltext_other_sort_or_unbounded_request_is_not() {
        let fulltext = SearchQuery {
            fulltext: Some("cat".to_string()),
            ..SearchQuery::default()
        };
        assert!(!eligible(
            &ItemFilter::default(),
            &fulltext,
            &no_sort(),
            &bounded()
        ));
        let title = ResourceSort {
            key: SortKey::Text(Shelved::Title),
            descending: false,
        };
        assert!(!eligible(
            &ItemFilter::default(),
            &SearchQuery::default(),
            &title,
            &bounded()
        ));
        let created = ResourceSort {
            key: SortKey::Column(Column::Created),
            descending: true,
        };
        assert!(!eligible(
            &ItemFilter::default(),
            &SearchQuery::default(),
            &created,
            &bounded()
        ));
        // A non-numeric `page` keeps no `LIMIT`, so the window is read in
        // memory (`params::ordered_page`).
        assert!(!eligible(
            &ItemFilter::default(),
            &SearchQuery::default(),
            &no_sort(),
            &Limit::ALL
        ));
    }
}
