//! `items`, `item_sets`, `media` and `value_annotations`.
//!
//! `ItemRepresentation::getResourceJsonLd`, `ItemSetRepresentation`,
//! `MediaRepresentation` and `ValueAnnotationRepresentation` build the
//! per-kind blocks; `AbstractResourceEntityRepresentation::getJsonLd` builds
//! the common block. `assets`, `jobs` and `modules` live in [`super::system`].

use std::collections::HashMap;

use omeka_db::ids::{AssetId, ClassId, ItemId, ItemSetId, MediaId, ResourceId};
use omeka_db::repos::{
    ItemFilter, ItemRepo, ItemSetRepo, MediaRepo, MediaVisibility, Paging, RelationRepo,
    ResourceRepo, ValueQuery,
};
use omeka_db::rows::{
    AssetRow, Counted, ItemRow, ItemSetRow, MediaRow, ValueAnnotationRow, resource_type,
};
use omeka_db::with_db;
use omeka_media::kind::{KindInput, MediaKind};
use omeka_media::store::{Download, FileKind};

use super::order::{ResourceSort, order_page};
use super::paging::{Limit, Window, ordered_page};
use super::params::Sort;
use super::query::{
    Reach, SearchQuery, fulltext_matches, id_filter, id_matches, item_filter, item_set_filter,
    media_filter, media_visibility, reach, relevance_page, work_filters,
};
use super::relations::{Page, Relations};
use super::response::link_header;
use super::values::{reverse_map, value_map};
use super::window;
use super::{
    Api, THUMBNAIL_TYPES, db_error, empty_thumbnail_urls, jsonld_date, not_found, parse_id,
    resource_ref, resource_ref_opt, system,
};
use crate::derivatives::Unrecorded;
use crate::errors::ApiError;
use crate::read::params::Params;
use crate::read::response::{ApiResponse, JoinedArrays, serialize};
use crate::revision;
use crate::wire::{JsonLdType, ResourceRef, ThumbnailDisplayUrls, ThumbnailUrls, ValueMap};

// ---------------------------------------------------------------- items

pub async fn search_items(api: &Api<'_>, params: &Params) -> Result<ApiResponse, ApiError> {
    items_listed(api, params, GROUP).await
}

/// [`search_items`], its documents made for `group` rows at a time.
pub(super) async fn items_listed(
    api: &Api<'_>,
    params: &Params,
    group: usize,
) -> Result<ApiResponse, ApiError> {
    let window = Window::from_params(params);
    let (total, page) = item_page(api, params).await?;
    let mut body = JoinedArrays::default();
    for rows in page.chunks(group) {
        body.push(&items_body(api, rows).await?);
    }
    let body = body.end();
    Ok(ApiResponse::listing(
        body,
        total,
        link_header(api.base(), "items", params, &window, total),
    ))
}

/// The JSON array of the documents of `rows`.
pub(super) async fn items_body(api: &Api<'_>, rows: &[ItemRow]) -> Result<String, ApiError> {
    let relations = item_relations(api, rows).await?;
    let documents: Vec<_> = rows
        .iter()
        .map(|row| item_doc(api, row, &relations))
        .collect();
    serialize(&documents)
}

/// What the documents of `rows` read, the pictures of their primary media with it.
async fn item_relations(api: &Api<'_>, rows: &[ItemRow]) -> Result<Relations, ApiError> {
    let mut relations = Relations::load(
        api,
        Page::Items,
        rows.iter()
            .map(|row| (row.resource.id.0, row.resource.resource_template_id)),
    )
    .await?;
    let unrecorded = rows
        .iter()
        .filter_map(|row| item_picture(api, &relations, row))
        .collect();
    relations.look_for_thumbnails(api, unrecorded).await?;
    Ok(relations)
}

/// The primary media that an item document shows, when its row does not record thumbnails. An item
/// with a picture of its own shows none of its media.
pub(super) fn item_picture(
    api: &Api<'_>,
    relations: &Relations,
    row: &ItemRow,
) -> Option<Unrecorded> {
    if row.resource.thumbnail_id.is_some() {
        return None;
    }
    let media = visible_media(api, relations, row.id());
    primary_media_of(&media, row.primary_media_id).and_then(Unrecorded::of)
}

/// Rows per group in the read of a list. What the documents print is read and kept for one group at
/// a time: a list as long as the collection keeps its rows and its text, not all that they print.
const GROUP: usize = 500;

/// The documents [`search_items`] answers `params` with, as one JSON array per group of rows. One
/// statement reads the rows, so the list and its order are of one moment.
pub(crate) async fn item_arrays<E: From<ApiError>>(
    api: &Api<'_>,
    params: &Params,
    mut take: impl FnMut(String) -> Result<(), E>,
) -> Result<(), E> {
    let (_, rows) = item_page(api, params).await?;
    for group in rows.chunks(GROUP) {
        take(items_body(api, group).await?)?;
    }
    Ok(())
}

/// The rows of the items an items search answers with, and how many it matches.
pub(super) async fn item_page(
    api: &Api<'_>,
    params: &Params,
) -> Result<(i64, Vec<ItemRow>), ApiError> {
    let limit = Limit::from_params(params);
    let sort = ResourceSort::read(api, params).await?;
    let filter = item_filter(params);
    let search = item_search(api, params).await?;
    if window::eligible(&search, &sort, &limit) {
        let read = window::read(api, &filter, &search, &sort, &limit).await?;
        Ok((read.total, read.rows))
    } else {
        in_memory_page(api, &filter, &search, &sort, &limit, params).await
    }
}

/// [`Api::item_values`]: the rows of [`search_items`], each with the values its document has.
pub(crate) async fn item_values<T>(
    api: &Api<'_>,
    params: &Params,
    read: impl Fn(&ValueMap) -> T,
) -> Result<Vec<T>, ApiError> {
    let (_, rows) = item_page(api, params).await?;
    let mut items = Vec::with_capacity(rows.len());
    for group in rows.chunks(GROUP) {
        let relations = Relations::load(
            api,
            Page::Values,
            group
                .iter()
                .map(|row| (row.resource.id.0, row.resource.resource_template_id)),
        )
        .await?;
        items.extend(group.iter().map(|row| {
            let resource = &row.resource;
            read(&value_map(
                api,
                &relations,
                resource.id,
                resource.resource_template_id,
            ))
        }));
    }
    Ok(items)
}

/// The list endpoint's in-memory window: every row the filter matches, the
/// caller's visibility, the ordering, then the page slice
/// ([`super::order::order_page`]).
async fn in_memory_page(
    api: &Api<'_>,
    filter: &ItemFilter,
    search: &SearchQuery,
    sort: &ResourceSort,
    limit: &Limit,
    params: &Params,
) -> Result<(i64, Vec<ItemRow>), ApiError> {
    let matches = fulltext_matches(api, "items", search.fulltext.as_deref()).await?;
    let rows = matching_rows(api, filter, search, matches.as_ref()).await?;
    match (&matches, params.sort_by_is_default()) {
        (Some(hits), true) => Ok(relevance_page(
            rows,
            sort.descending,
            limit,
            |row| row.id().0,
            |row| hits.get(&row.id().0).copied().unwrap_or(0.0),
        )),
        _ => order_page(api, rows, sort, limit, |row| &row.resource).await,
    }
}

/// The advanced search half of an item query, against a catalog that can
/// resolve its property terms.
async fn item_search(api: &Api<'_>, params: &Params) -> Result<SearchQuery, ApiError> {
    if !params.rows("property").is_empty() {
        // A `property[i][property]` row names a term the page's own rows need
        // not name, so the term table is loaded before the query resolves it.
        api.fill_catalog().await?;
    }
    let mut search = SearchQuery::parse(params, api.catalog(), media_visibility(api.actor()));
    search.filter.work = work_filters(params, api.actor());
    Ok(search)
}

/// The two halves of an items query as [`matching_item_ids`] reads them, for a caller that asks it
/// about an item it is writing.
pub(crate) async fn item_query(
    api: &Api<'_>,
    params: &Params,
) -> Result<(ItemFilter, SearchQuery), ApiError> {
    Ok((item_filter(params), item_search(api, params).await?))
}

/// Every item row an items query selects for the caller, in id order, with no
/// page window: the list endpoint's matching, for a caller that needs the set.
pub(crate) async fn query_rows(api: &Api<'_>, params: &Params) -> Result<Vec<ItemRow>, ApiError> {
    let search = item_search(api, params).await?;
    let matches = fulltext_matches(api, "items", search.fulltext.as_deref()).await?;
    matching_rows(api, &item_filter(params), &search, matches.as_ref()).await
}

/// [`Api::item_titles`]: the rows of [`query_rows`], and one statement for the titles that came
/// from a value the caller may not see.
pub(crate) async fn item_titles(
    api: &Api<'_>,
    params: &Params,
) -> Result<Vec<(ItemId, Option<String>)>, ApiError> {
    let rows = query_rows(api, params).await?;
    let ids: Vec<ResourceId> = rows.iter().map(|row| row.resource.id).collect();
    let mut hidden: HashMap<ResourceId, Option<String>> =
        with_db!(api.pool(), |db| RelationRepo::new(db)
            .hidden_titles(&ids, media_visibility(api.actor()))
            .await)
        .map_err(db_error)?
        .into_iter()
        .collect();
    Ok(rows
        .into_iter()
        .map(|row| {
            let title = match hidden.remove(&row.resource.id) {
                Some(shown) => shown,
                None => row.resource.title.clone(),
            };
            (row.id(), title)
        })
        .collect())
}

/// Every item row the query and the caller's visibility keep, in id order.
async fn matching_rows(
    api: &Api<'_>,
    filter: &ItemFilter,
    search: &SearchQuery,
    fulltext: Option<&std::collections::BTreeMap<u64, f64>>,
) -> Result<Vec<ItemRow>, ApiError> {
    let mut query = search.filter.clone();
    // A chunk of [`matching_item_ids`] stands in the filter; any other caller's ids do not.
    match reach(fulltext, query.ids.as_deref().or(search.ids.as_deref())) {
        Reach::Nothing => return Ok(Vec::new()),
        Reach::Ids(ids) => query.ids = Some(ids),
        Reach::Filter => {}
    }
    let rows = with_db!(api.pool(), |db| ItemRepo::new(db)
        .list_filtered(filter, &query, &Paging::default())
        .await)
    .map_err(db_error)?;
    Ok(rows
        .into_iter()
        .filter(|row| api.sees(row.resource.is_public, row.resource.owner_id))
        .filter(|row| id_matches(&search.ids, row.id().0))
        .filter(|row| fulltext.is_none_or(|hits| hits.contains_key(&row.id().0)))
        .collect())
}

/// Ids per statement when a query names items by id.
const ID_CHUNK: usize = 1000;

/// The ids of every item an item query selects for this caller, ascending,
/// with no window: `search('items', $query, ['returnScalar' => 'id'])`.
/// `within` narrows the answer to those items, as if the query also named them.
///
/// The `id` list is rendered into SQL here, a chunk at a time, so a query that
/// names a few items reads those rows rather than every row.
pub(crate) async fn matching_item_ids(
    api: &Api<'_>,
    params: &Params,
    within: Option<&[ItemId]>,
) -> Result<Vec<ItemId>, ApiError> {
    let filter = item_filter(params);
    let mut search = item_search(api, params).await?;
    let fulltext = fulltext_matches(api, "items", search.fulltext.as_deref()).await?;
    let within: Option<Vec<i64>> = within.map(|items| {
        items
            .iter()
            .filter_map(|id| i64::try_from(id.0).ok())
            .collect()
    });
    let named = match (search.ids.take(), within) {
        (None, None) => None,
        (Some(ids), None) | (None, Some(ids)) => Some(ids),
        (Some(ids), Some(within)) => {
            Some(ids.into_iter().filter(|id| within.contains(id)).collect())
        }
    };
    let chunks: Vec<Option<Vec<i64>>> = match named {
        None => vec![None],
        Some(ids) => ids
            .chunks(ID_CHUNK)
            .map(|chunk| Some(chunk.to_vec()))
            .collect(),
    };
    let mut ids = Vec::new();
    for chunk in chunks {
        search.filter.ids = chunk;
        let rows = matching_rows(api, &filter, &search, fulltext.as_ref()).await?;
        ids.extend(rows.iter().map(ItemRow::id));
    }
    ids.sort_unstable();
    ids.dedup();
    Ok(ids)
}

/// Whether an item query reads as a filter at all: a query whose values all drop out selects what
/// no query selects. A field nobody knows counts as dropped, because "has no value" is true of
/// every item for it.
pub(crate) async fn narrows_items(api: &Api<'_>, params: &Params) -> Result<bool, ApiError> {
    let search = item_search(api, params).await?;
    let unknown_field = |row: &ValueQuery| row.property == Some(omeka_db::ids::PropertyId(0));
    if search.filter.value.iter().any(unknown_field) {
        return Ok(false);
    }
    let nothing = Params::default();
    Ok(search != item_search(api, &nothing).await? || item_filter(params) != item_filter(&nothing))
}

/// How many items an item query selects for this caller: the length of [`matching_item_ids`]
/// with no `within`. A query with no `id` and no `fulltext_search` is one SQL `COUNT` over the
/// list's own `WHERE` and the caller's visibility, so a count of a large list loads no row.
pub(crate) async fn matching_item_count(api: &Api<'_>, params: &Params) -> Result<i64, ApiError> {
    let search = item_search(api, params).await?;
    if search.ids.is_some() || search.fulltext.is_some() {
        let ids = matching_item_ids(api, params, None).await?;
        return Ok(i64::try_from(ids.len()).unwrap_or(i64::MAX));
    }
    with_db!(api.pool(), |db| ItemRepo::new(db)
        .count_filtered(
            &item_filter(params),
            &search.filter,
            media_visibility(api.actor())
        )
        .await)
    .map_err(db_error)
}

/// `saved` is the number of the save that this read answers.
pub async fn read_item(
    api: &Api<'_>,
    raw_id: &str,
    saved: Option<u64>,
) -> Result<ApiResponse, ApiError> {
    let id = parse_id(ITEM_CLASS, raw_id)?;
    let number = revision::number(api, Counted::Resource(ResourceId(id)), saved).await?;
    let Some(row) =
        with_db!(api.pool(), |db| ItemRepo::new(db).get(ItemId(id)).await).map_err(db_error)?
    else {
        return Err(not_found(ITEM_CLASS, raw_id));
    };
    if !api.sees(row.resource.is_public, row.resource.owner_id) {
        return Err(not_found(ITEM_CLASS, raw_id));
    }
    item_document(api, &row, number).await
}

/// The `Item` document for a row, as `read_item` answers it. A delete answers
/// with the row it removed (`Api\Manager::finalize` renders the representation),
/// and it has already passed the entity authorization a read applies.
pub(crate) async fn item_document(
    api: &Api<'_>,
    row: &ItemRow,
    number: Option<u64>,
) -> Result<ApiResponse, ApiError> {
    let relations = item_relations(api, std::slice::from_ref(row)).await?;
    let mut document = item_doc(api, row, &relations);
    document.revision = revision::member(number, row.resource.modified);
    Ok(ApiResponse::document(serialize(&document)?))
}

const ITEM_CLASS: &str = "Omeka\\Entity\\Item";

pub(crate) fn item_doc(
    api: &Api<'_>,
    row: &ItemRow,
    relations: &Relations,
) -> crate::wire::item::Item {
    let base = api.base();
    let resource = &row.resource;
    let media = visible_media(api, relations, row.id());
    let primary = primary_media_of(&media, row.primary_media_id);
    let media_refs: Vec<ResourceRef> = media
        .iter()
        .map(|row| resource_ref(base, "media", row.id().0))
        .collect();
    let item_sets: Vec<ResourceRef> = relations
        .item_sets_of(resource.id.0)
        .iter()
        .map(|id| resource_ref(base, "item_sets", id.0))
        .collect();
    // `ItemRepresentation::sites`: every site the item belongs to, whether or
    // not the site is public.
    let sites: Vec<ResourceRef> = relations
        .sites_of(resource.id.0)
        .iter()
        .map(|id| resource_ref(base, "sites", id.0))
        .collect();
    crate::wire::item::Item {
        context: base.api_context(),
        id: base.api_resource("items", resource.id.0),
        jsonld_type: jsonld_type(api, "o:Item", resource.resource_class_id),
        o_id: resource.id.0,
        is_public: resource.is_public,
        owner: resource_ref_opt(base, "users", resource.owner_id.map(|id| id.0)),
        resource_class: resource_ref_opt(
            base,
            "resource_classes",
            resource.resource_class_id.map(|id| id.0),
        ),
        resource_template: resource_ref_opt(
            base,
            "resource_templates",
            resource.resource_template_id.map(|id| id.0),
        ),
        thumbnail: resource_ref_opt(base, "assets", resource.thumbnail_id.map(|id| id.0)),
        title: relations.title(resource),
        thumbnail_display_urls: thumbnails(api, relations, resource.thumbnail_id, || {
            primary.map(|media| Shown::of(relations, media, resource.is_public))
        }),
        created: jsonld_date(resource.created),
        modified: resource.modified.map(jsonld_date),
        revision: None,
        // `ItemRepresentation::primaryMedia`: the stored primary media when it
        // is visible, otherwise the first visible media.
        primary_media: primary.map(|media| resource_ref(base, "media", media.id().0)),
        media: media_refs,
        item_set: item_sets,
        site: sites,
        values: value_map(api, relations, resource.id, resource.resource_template_id),
        reverse: reverse_map(api, relations, resource.id),
    }
}

// ------------------------------------------------------------- item_sets

pub async fn search_item_sets(api: &Api<'_>, params: &Params) -> Result<ApiResponse, ApiError> {
    let window = Window::from_params(params);
    let limit = Limit::from_params(params);
    let sort = ResourceSort::read(api, params).await?;
    let filter = item_set_filter(params);
    if !params.rows("property").is_empty() {
        // A `property[i][property]` row names a term the page's own rows need
        // not name, so the term table is loaded before the query resolves it.
        api.fill_catalog().await?;
    }
    let search = SearchQuery::parse(params, api.catalog(), media_visibility(api.actor()));
    let rows = with_db!(api.pool(), |db| ItemSetRepo::new(db)
        .list_filtered(&filter, &search.filter, &Paging::default())
        .await)
    .map_err(db_error)?;
    let matches = fulltext_matches(api, "item_sets", search.fulltext.as_deref()).await?;
    let rows: Vec<ItemSetRow> = rows
        .into_iter()
        .filter(|row| api.sees(row.resource.is_public, row.resource.owner_id))
        .filter(|row| id_matches(&search.ids, row.id().0))
        .filter(|row| {
            matches
                .as_ref()
                .is_none_or(|hits| hits.contains_key(&row.id().0))
        })
        .collect();
    let (total, page) = match (&matches, params.sort_by_is_default()) {
        (Some(hits), true) => relevance_page(
            rows,
            sort.descending,
            &limit,
            |row| row.id().0,
            |row| hits.get(&row.id().0).copied().unwrap_or(0.0),
        ),
        _ if params.get("sort_by") == Some("item_count") => {
            item_count_page(api, rows, sort.descending, &limit).await?
        }
        _ => order_page(api, rows, &sort, &limit, |row| &row.resource).await?,
    };
    let relations = item_set_relations(api, &page).await?;
    let mut documents = Vec::with_capacity(page.len());
    for row in &page {
        documents.push(item_set_doc(api, row, &relations));
    }
    let body = serialize(&documents)?;
    Ok(ApiResponse::listing(
        body,
        total,
        link_header(api.base(), "item_sets", params, &window, total),
    ))
}

/// `saved` is the number of the save that this read answers.
pub async fn read_item_set(
    api: &Api<'_>,
    raw_id: &str,
    saved: Option<u64>,
) -> Result<ApiResponse, ApiError> {
    let id = parse_id(ITEM_SET_CLASS, raw_id)?;
    let number = revision::number(api, Counted::Resource(ResourceId(id)), saved).await?;
    let Some(row) = with_db!(api.pool(), |db| ItemSetRepo::new(db)
        .get(ItemSetId(id))
        .await)
    .map_err(db_error)?
    else {
        return Err(not_found(ITEM_SET_CLASS, raw_id));
    };
    if !api.sees(row.resource.is_public, row.resource.owner_id) {
        return Err(not_found(ITEM_SET_CLASS, raw_id));
    }
    item_set_document(api, &row, number).await
}

/// What the documents of `rows` read, as [`item_relations`] is for items.
async fn item_set_relations(api: &Api<'_>, rows: &[ItemSetRow]) -> Result<Relations, ApiError> {
    let mut relations = Relations::load(
        api,
        Page::ItemSets,
        rows.iter()
            .map(|row| (row.resource.id.0, row.resource.resource_template_id)),
    )
    .await?;
    let unrecorded = rows
        .iter()
        .filter_map(|row| item_set_picture(api, &relations, row))
        .collect();
    relations.look_for_thumbnails(api, unrecorded).await?;
    Ok(relations)
}

/// [`item_picture`] for an item set.
pub(super) fn item_set_picture(
    api: &Api<'_>,
    relations: &Relations,
    row: &ItemSetRow,
) -> Option<Unrecorded> {
    if row.resource.thumbnail_id.is_some() {
        return None;
    }
    item_set_primary_media(api, relations, row.id()).and_then(Unrecorded::of)
}

/// The `ItemSet` document for a row, as `read_item_set` answers it.
pub(crate) async fn item_set_document(
    api: &Api<'_>,
    row: &ItemSetRow,
    number: Option<u64>,
) -> Result<ApiResponse, ApiError> {
    let relations = item_set_relations(api, std::slice::from_ref(row)).await?;
    let mut document = item_set_doc(api, row, &relations);
    document.revision = revision::member(number, row.resource.modified);
    Ok(ApiResponse::document(serialize(&document)?))
}

const ITEM_SET_CLASS: &str = "Omeka\\Entity\\ItemSet";

pub(crate) fn item_set_doc(
    api: &Api<'_>,
    row: &ItemSetRow,
    relations: &Relations,
) -> crate::wire::item_set::ItemSet {
    let base = api.base();
    let resource = &row.resource;
    let primary = item_set_primary_media(api, relations, row.id());
    crate::wire::item_set::ItemSet {
        context: base.api_context(),
        id: base.api_resource("item_sets", resource.id.0),
        jsonld_type: jsonld_type(api, "o:ItemSet", resource.resource_class_id),
        o_id: resource.id.0,
        is_public: resource.is_public,
        owner: resource_ref_opt(base, "users", resource.owner_id.map(|id| id.0)),
        resource_class: resource_ref_opt(
            base,
            "resource_classes",
            resource.resource_class_id.map(|id| id.0),
        ),
        resource_template: resource_ref_opt(
            base,
            "resource_templates",
            resource.resource_template_id.map(|id| id.0),
        ),
        thumbnail: resource_ref_opt(base, "assets", resource.thumbnail_id.map(|id| id.0)),
        title: relations.title(resource),
        thumbnail_display_urls: thumbnails(api, relations, resource.thumbnail_id, || {
            let is_public = |media: &MediaRow| relations.item_is_public(media.item_id.0);
            primary.map(|media| Shown::of(relations, media, is_public(media)))
        }),
        created: jsonld_date(resource.created),
        modified: resource.modified.map(jsonld_date),
        revision: None,
        is_open: row.is_open,
        items: base.items_for_item_set(resource.id.0),
        values: value_map(api, relations, resource.id, resource.resource_template_id),
        reverse: reverse_map(api, relations, resource.id),
    }
}

/// `ItemSetRepresentation::primaryMedia`: the first item's primary media.
fn item_set_primary_media<'r>(
    api: &Api<'_>,
    relations: &'r Relations,
    set: ItemSetId,
) -> Option<&'r MediaRow> {
    let (item, primary) = relations.first_item_of(set.0)?;
    if !relations.sees_item(api, item) {
        return None;
    }
    let media = visible_media(api, relations, ItemId(item));
    primary_media_of(&media, primary)
}

/// `ItemSetAdapter::sortQuery` for `sort_by=item_count`: `SIZE(omeka_root.items)`, then the id.
///
/// Doctrine renders `SIZE` on a many-to-many as a count over the join table alone, so no
/// visibility filter reaches it: upstream orders by every item a set holds, the caller's or not.
/// The port matches that order, so the count here is not the caller-visible count that
/// `/api/romeka/item-sets/counts` answers. `docs/compat.md` records it.
async fn item_count_page(
    api: &Api<'_>,
    rows: Vec<ItemSetRow>,
    descending: bool,
    limit: &Limit,
) -> Result<(i64, Vec<ItemSetRow>), ApiError> {
    let ids: Vec<ItemSetId> = rows.iter().map(ItemSetRow::id).collect();
    let counts: std::collections::HashMap<ItemSetId, i64> =
        super::place_counts::item_counts(api, &ids, MediaVisibility::All, MediaVisibility::All)
            .await?
            .into_iter()
            .map(|count| (count.item_set, count.items))
            .collect();
    let count_of = |row: &ItemSetRow| counts.get(&row.id()).copied().unwrap_or(0);
    Ok(ordered_page(rows, descending, limit, |a, b| {
        count_of(a)
            .cmp(&count_of(b))
            .then(a.resource.id.cmp(&b.resource.id))
    }))
}

// ---------------------------------------------------------------- media

pub async fn search_media(api: &Api<'_>, params: &Params) -> Result<ApiResponse, ApiError> {
    media_listed(api, params, GROUP).await
}

/// [`search_media`], its documents made for `group` rows at a time.
pub(super) async fn media_listed(
    api: &Api<'_>,
    params: &Params,
    group: usize,
) -> Result<ApiResponse, ApiError> {
    let window = Window::from_params(params);
    let (total, page) = media_page(api, params).await?;
    let mut body = JoinedArrays::default();
    for rows in page.chunks(group) {
        body.push(&media_body(api, rows).await?);
    }
    let body = body.end();
    Ok(ApiResponse::listing(
        body,
        total,
        link_header(api.base(), "media", params, &window, total),
    ))
}

/// The documents [`search_media`] answers `params` with, in groups as [`item_arrays`] gives them.
pub(crate) async fn media_arrays<E: From<ApiError>>(
    api: &Api<'_>,
    params: &Params,
    mut take: impl FnMut(String) -> Result<(), E>,
) -> Result<(), E> {
    let (_, rows) = media_page(api, params).await?;
    for group in rows.chunks(GROUP) {
        take(media_body(api, group).await?)?;
    }
    Ok(())
}

/// The rows of the media a media search answers with, and how many it matches.
async fn media_page(api: &Api<'_>, params: &Params) -> Result<(i64, Vec<MediaRow>), ApiError> {
    let limit = Limit::from_params(params);
    let sort = ResourceSort::read(api, params).await?;
    let search = media_search(api, params).await?;
    let fixity = params.get("romeka_fixity").is_some();
    if window::media_eligible(&search, &sort, &limit, fixity) {
        let read = window::read_media(api, &media_filter(params), &search, &sort, &limit).await?;
        return Ok((read.total, read.rows));
    }
    let (rows, matches) = matching_media(api, params, &search).await?;
    match (&matches, params.sort_by_is_default()) {
        (Some(hits), true) => Ok(relevance_page(
            rows,
            sort.descending,
            &limit,
            |row| row.id().0,
            |row| hits.get(&row.id().0).copied().unwrap_or(0.0),
        )),
        _ => order_page(api, rows, &sort, &limit, |row| &row.resource).await,
    }
}

/// The JSON array of the documents of `rows`.
async fn media_body(api: &Api<'_>, rows: &[MediaRow]) -> Result<String, ApiError> {
    let mut relations = Relations::load(
        api,
        Page::Plain,
        rows.iter()
            .map(|row| (row.resource.id.0, row.resource.resource_template_id)),
    )
    .await?;
    relations
        .load_owners(api, rows.iter().map(|row| row.item_id.0))
        .await?;
    relations
        .load_derivatives(api, rows.iter().map(MediaRow::id))
        .await?;
    relations
        .look_for_thumbnails(api, rows.iter().filter_map(Unrecorded::of).collect())
        .await?;
    let documents: Vec<_> = rows
        .iter()
        .map(|row| media_doc(api, row, &relations))
        .collect();
    serialize(&documents)
}

/// The advanced search half of a media query, as [`item_search`] is for items.
async fn media_search(api: &Api<'_>, params: &Params) -> Result<SearchQuery, ApiError> {
    if !params.rows("property").is_empty() {
        // A `property[i][property]` row names a term the page's own rows need
        // not name, so the term table is loaded before the query resolves it.
        api.fill_catalog().await?;
    }
    Ok(SearchQuery::parse(
        params,
        api.catalog(),
        media_visibility(api.actor()),
    ))
}

/// Every media a media search matches for the caller, before the page is cut, with the fulltext
/// scores when the search has a fulltext term.
async fn matching_media(
    api: &Api<'_>,
    params: &Params,
    search: &SearchQuery,
) -> Result<(Vec<MediaRow>, Option<std::collections::BTreeMap<u64, f64>>), ApiError> {
    let filter = media_filter(params);
    let matches = fulltext_matches(api, "media", search.fulltext.as_deref()).await?;
    let mut query = search.filter.clone();
    match reach(matches.as_ref(), search.ids.as_deref()) {
        Reach::Nothing => return Ok((Vec::new(), matches)),
        Reach::Ids(ids) => query.ids = Some(ids),
        Reach::Filter => {}
    }
    let rows = with_db!(api.pool(), |db| MediaRepo::new(db)
        .list_filtered(
            &filter,
            &query,
            media_visibility(api.actor()),
            &Paging::default()
        )
        .await)
    .map_err(db_error)?;
    let fixity = crate::fixity::view::media_filter(
        api,
        params.get("romeka_fixity"),
        params.get("romeka_fixity_job"),
    )
    .await?;
    let rows: Vec<MediaRow> = rows
        .into_iter()
        .filter(|row| id_matches(&search.ids, row.id().0))
        .filter(|row| {
            matches
                .as_ref()
                .is_none_or(|hits| hits.contains_key(&row.id().0))
        })
        .filter(|row| fixity.as_ref().is_none_or(|shown| shown.holds(row.id().0)))
        .collect();
    Ok((rows, matches))
}

/// `saved` is the number of the save that this read answers.
pub async fn read_media(
    api: &Api<'_>,
    raw_id: &str,
    saved: Option<u64>,
) -> Result<ApiResponse, ApiError> {
    let id = parse_id(MEDIA_CLASS, raw_id)?;
    let number = revision::number(api, Counted::Resource(ResourceId(id)), saved).await?;
    let Some(row) = with_db!(api.pool(), |db| MediaRepo::new(db)
        .get_visible(MediaId(id), media_visibility(api.actor()))
        .await)
    .map_err(db_error)?
    else {
        return Err(not_found(MEDIA_CLASS, raw_id));
    };
    media_document(api, &row, number).await
}

/// The `Media` document for a row, as `read_media` answers it.
pub(crate) async fn media_document(
    api: &Api<'_>,
    row: &MediaRow,
    number: Option<u64>,
) -> Result<ApiResponse, ApiError> {
    let mut relations = Relations::load(
        api,
        Page::Plain,
        [(row.resource.id.0, row.resource.resource_template_id)],
    )
    .await?;
    relations.load_owners(api, [row.item_id.0]).await?;
    relations.load_derivatives(api, [row.id()]).await?;
    relations
        .look_for_thumbnails(api, Unrecorded::of(row).into_iter().collect())
        .await?;
    let mut document = media_doc(api, row, &relations);
    document.revision = revision::member(number, row.resource.modified);
    Ok(ApiResponse::document(serialize(&document)?))
}

const MEDIA_CLASS: &str = "Omeka\\Entity\\Media";

pub(crate) fn media_doc(
    api: &Api<'_>,
    row: &MediaRow,
    relations: &Relations,
) -> crate::wire::media::Media {
    let base = api.base();
    let resource = &row.resource;
    let filename = media_filename(row);
    let shown = Shown::of(relations, row, relations.item_is_public(row.item_id.0));
    let thumbnail_urls = media_thumbnail_urls(api, shown);
    let original_url = if row.has_original {
        filename.as_ref().map(|name| {
            let download = Download::of(row.media_type.as_deref(), row.source.as_deref(), name);
            api.files().original(&format!("original/{name}"), &download)
        })
    } else {
        None
    };
    let (jsonld_type, cnt_chars, cnt_character_encoding) = media_jsonld_type(api, row);
    crate::wire::media::Media {
        context: base.api_context(),
        id: base.api_resource("media", resource.id.0),
        jsonld_type,
        o_id: resource.id.0,
        is_public: resource.is_public,
        owner: resource_ref_opt(base, "users", resource.owner_id.map(|id| id.0)),
        resource_class: resource_ref_opt(
            base,
            "resource_classes",
            resource.resource_class_id.map(|id| id.0),
        ),
        resource_template: resource_ref_opt(
            base,
            "resource_templates",
            resource.resource_template_id.map(|id| id.0),
        ),
        thumbnail: resource_ref_opt(base, "assets", resource.thumbnail_id.map(|id| id.0)),
        title: relations.title(resource),
        thumbnail_display_urls: thumbnails(api, relations, resource.thumbnail_id, || Some(shown)),
        created: jsonld_date(resource.created),
        modified: resource.modified.map(jsonld_date),
        revision: None,
        ingester: row.ingester.clone(),
        renderer: Some(row.renderer.clone()),
        item: resource_ref(base, "items", row.item_id.0),
        source: row.source.clone(),
        media_type: row.media_type.clone(),
        kind: Some(media_kind(shown).name().to_string()),
        sha256: row.sha256.clone(),
        size: row.size.and_then(|size| u64::try_from(size).ok()),
        filename,
        lang: row.lang.clone(),
        alt_text: row.alt_text.clone(),
        original_url,
        preview: Some(crate::derivatives::preview(
            relations.derivatives(row.id()),
            shown.has_thumbnails,
        )),
        access: crate::derivatives::access_copy(
            relations.derivatives(row.id()),
            row.storage_id.as_deref(),
            row.media_type.as_deref(),
            row.extension.as_deref(),
        )
        .map(|copy| crate::wire::media::MediaAccess::of(&copy, api.files())),
        thumbnail_urls,
        // `MediaRepresentation::mediaData` returns the `data` column, which
        // Doctrine 2's `JsonArrayType` hydrates as `[]` when the column is NULL,
        // so a media that stored no payload answers `[]` and not `null`.
        data: Some(
            row.data
                .clone()
                .unwrap_or_else(|| serde_json::Value::Array(Vec::new())),
        ),
        values: value_map(api, relations, resource.id, resource.resource_template_id),
        reverse: reverse_map(api, relations, resource.id),
        cnt_chars,
        cnt_character_encoding,
    }
}

/// `Module::filterHtmlMediaJsonLd` (`application/Module.php:397-408`): the
/// `rep.resource.json` listener replaces `@type` with `o-cnt:ContentAsText` and
/// adds `o-cnt:chars` and `o-cnt:characterEncoding` for html media. It runs
/// after the class-derived type is set, so the html type is always the plain
/// string; a resource class cannot add a second term.
fn media_jsonld_type(
    api: &Api<'_>,
    row: &MediaRow,
) -> (JsonLdType, Option<String>, Option<String>) {
    if row.ingester != "html" {
        return (
            jsonld_type(api, "o:Media", row.resource.resource_class_id),
            None,
            None,
        );
    }
    let chars = row
        .data
        .as_ref()
        .and_then(|data| data.get("html"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_string);
    (
        JsonLdType::single("o-cnt:ContentAsText"),
        chars,
        Some("UTF-8".to_string()),
    )
}

// --------------------------------------------------- value_annotations

pub async fn search_value_annotations(
    api: &Api<'_>,
    params: &Params,
) -> Result<ApiResponse, ApiError> {
    let window = Window::from_params(params);
    let limit = Limit::from_params(params);
    let rows = system::annotation_rows(api.pool()).await?;
    let needle = search_needle(params);
    let ids = id_filter(params);
    let rows: Vec<ValueAnnotationRow> = rows
        .into_iter()
        .filter(|row| api.sees(row.is_public, row.owner_id))
        .filter(|row| id_matches(&ids, row.id.0))
        .filter(|row| {
            params
                .bool("is_public")
                .is_none_or(|want| row.is_public == want)
        })
        .filter(|row| {
            params
                .id("owner_id")
                .is_none_or(|want: omeka_db::ids::UserId| row.owner_id == Some(want))
        })
        .filter(|row| matches_search(row.title.as_deref(), needle.as_deref()))
        .map(|resource| ValueAnnotationRow { resource })
        .collect();
    // `ValueAnnotationAdapter` declares no `sortFields`, so
    // `AbstractEntityAdapter::sortQuery` orders by `id` for every `sort_by`.
    let (total, page) = ordered_page(
        rows,
        Sort::from_params(params).descending,
        &limit,
        |a, b| a.resource.id.cmp(&b.resource.id),
    );
    let relations = Relations::load(
        api,
        Page::Plain,
        page.iter()
            .map(|row| (row.resource.id.0, row.resource.resource_template_id)),
    )
    .await?;
    let mut documents = Vec::with_capacity(page.len());
    for row in &page {
        documents.push(value_annotation_doc(api, row, &relations));
    }
    let body = serialize(&documents)?;
    Ok(ApiResponse::listing(
        body,
        total,
        link_header(api.base(), "value_annotations", params, &window, total),
    ))
}

pub async fn read_value_annotation(api: &Api<'_>, raw_id: &str) -> Result<ApiResponse, ApiError> {
    let id = parse_id(ANNOTATION_CLASS, raw_id)?;
    let Some(resource) = with_db!(api.pool(), |db| ResourceRepo::new(db)
        .get(ResourceId(id))
        .await)
    .map_err(db_error)?
    else {
        return Err(not_found(ANNOTATION_CLASS, raw_id));
    };
    if resource.resource_type != resource_type::VALUE_ANNOTATION {
        return Err(not_found(ANNOTATION_CLASS, raw_id));
    }
    if !api.sees(resource.is_public, resource.owner_id) {
        return Err(not_found(ANNOTATION_CLASS, raw_id));
    }
    let row = ValueAnnotationRow {
        resource: resource.clone(),
    };
    value_annotation_document(api, &row).await
}

const ANNOTATION_CLASS: &str = "Omeka\\Entity\\ValueAnnotation";

/// The `ValueAnnotation` document for a resource row, as `read_value_annotation`
/// answers it. The generic `resources` reader dispatches on the row's kind and
/// reaches this for an annotation.
pub(crate) async fn value_annotation_document(
    api: &Api<'_>,
    row: &ValueAnnotationRow,
) -> Result<ApiResponse, ApiError> {
    let relations = Relations::load(
        api,
        Page::Plain,
        [(row.resource.id.0, row.resource.resource_template_id)],
    )
    .await?;
    Ok(ApiResponse::document(serialize(&value_annotation_doc(
        api, row, &relations,
    ))?))
}

pub(crate) fn value_annotation_doc(
    api: &Api<'_>,
    row: &ValueAnnotationRow,
    relations: &Relations,
) -> crate::wire::value_annotation::ValueAnnotation {
    let base = api.base();
    let resource = &row.resource;
    crate::wire::value_annotation::ValueAnnotation {
        context: base.api_context(),
        id: base.api_resource("value_annotations", resource.id.0),
        jsonld_type: jsonld_type(api, "o:ValueAnnotation", resource.resource_class_id),
        o_id: resource.id.0,
        is_public: resource.is_public,
        owner: resource_ref_opt(base, "users", resource.owner_id.map(|id| id.0)),
        resource_class: resource_ref_opt(
            base,
            "resource_classes",
            resource.resource_class_id.map(|id| id.0),
        ),
        resource_template: resource_ref_opt(
            base,
            "resource_templates",
            resource.resource_template_id.map(|id| id.0),
        ),
        thumbnail: resource_ref_opt(base, "assets", resource.thumbnail_id.map(|id| id.0)),
        title: relations.title(resource),
        // `AbstractRepresentation::thumbnailDisplayUrl`: a custom asset when one
        // is set, and a value annotation has no primary media to fall back to.
        thumbnail_display_urls: thumbnails(api, relations, resource.thumbnail_id, || None),
        created: jsonld_date(resource.created),
        modified: resource.modified.map(jsonld_date),
        values: value_map(api, relations, resource.id, resource.resource_template_id),
        reverse: reverse_map(api, relations, resource.id),
    }
}

// ------------------------------------------------------------- helpers

/// Every visible media of an item, in `position` order
/// (`Entity/Item.php` `@OrderBy({"position" = "ASC"})`).
fn visible_media<'r>(api: &Api<'_>, relations: &'r Relations, item: ItemId) -> Vec<&'r MediaRow> {
    relations
        .media_of(item.0)
        .iter()
        .filter(|row| api.sees(row.resource.is_public, row.resource.owner_id))
        .collect()
}

/// `ItemRepresentation::primaryMedia`: the stored primary media when one is
/// set and visible, otherwise the first visible media.
fn primary_media_of<'r>(media: &[&'r MediaRow], primary: Option<MediaId>) -> Option<&'r MediaRow> {
    match primary {
        Some(id) => media.iter().find(|row| row.id() == id).copied(),
        None => media.first().copied(),
    }
}

fn jsonld_type(api: &Api<'_>, primary: &str, class: Option<ClassId>) -> JsonLdType {
    let term = class.and_then(|id| api.catalog().class_term(id).map(str::to_string));
    JsonLdType::with_resource_class(primary, term)
}

/// `AbstractRepresentation::thumbnailDisplayUrl` for a resource entity: the
/// custom thumbnail asset when one is set, otherwise the primary media's
/// display URL for each type, otherwise nothing.
fn thumbnails<'r>(
    api: &Api<'_>,
    relations: &Relations,
    custom: Option<AssetId>,
    primary: impl FnOnce() -> Option<Shown<'r>>,
) -> ThumbnailDisplayUrls {
    if let Some(id) = custom {
        // `AssetRepresentation::thumbnail` returns the asset itself, so every
        // type shows its `assetUrl`.
        let Some(asset) = relations.asset(id.0) else {
            return empty_thumbnail_urls();
        };
        let url = api
            .files()
            .url(&format!("asset/{}", asset_filename(asset)), FileKind::Asset);
        return ThumbnailDisplayUrls {
            large: Some(url.clone()),
            medium: Some(url.clone()),
            square: Some(url),
        };
    }
    match primary() {
        Some(media) => media_display_urls(api, media),
        None => empty_thumbnail_urls(),
    }
}

/// A media as one document shows it, with whether its item is public: a
/// thumbnail URL is plain only when both are.
#[derive(Clone, Copy)]
pub(crate) struct Shown<'a> {
    media: &'a MediaRow,
    item_is_public: bool,
    /// Looked up once for the page, so the preview's state and the URLs agree.
    has_thumbnails: bool,
}

impl<'a> Shown<'a> {
    fn of(relations: &Relations, media: &'a MediaRow, item_is_public: bool) -> Self {
        Self {
            media,
            item_is_public,
            has_thumbnails: relations.has_thumbnails(media),
        }
    }

    fn thumbnail(self) -> FileKind {
        FileKind::Thumbnail {
            public: self.media.resource.is_public && self.item_is_public,
        }
    }
}

/// `Entity\Asset::getFilename`: the storage id plus the extension when there is
/// one.
fn asset_filename(row: &AssetRow) -> String {
    match row.extension.as_deref() {
        Some(extension) if !extension.is_empty() => format!("{}.{extension}", row.storage_id),
        _ => row.storage_id.clone(),
    }
}

/// `MediaRepresentation::thumbnailUrl` for the three configured types
/// (`Module::addTermDefinitionsToContext`'s `thumbnails.types`). A media with
/// no thumbnail file falls back to the asset for its media type, so a media
/// (and any resource whose primary media it is) always has three URLs.
fn media_display_urls(api: &Api<'_>, media: Shown<'_>) -> ThumbnailDisplayUrls {
    ThumbnailDisplayUrls {
        large: Some(media_display_url(api, media, "large")),
        medium: Some(media_display_url(api, media, "medium")),
        square: Some(media_display_url(api, media, "square")),
    }
}

fn media_display_url(api: &Api<'_>, shown: Shown<'_>, kind: &str) -> String {
    let media = shown.media;
    if shown.has_thumbnails
        && let Some(storage) = &media.storage_id
    {
        return api
            .files()
            .url(&format!("{kind}/{storage}.jpg"), shown.thumbnail());
    }
    api.base()
        .fallback_thumbnail_url(media.media_type.as_deref())
}

/// `MediaRepresentation::thumbnailUrls`: the PHP empty array when the media has
/// no thumbnails, otherwise one file URL per type.
fn media_thumbnail_urls(api: &Api<'_>, shown: Shown<'_>) -> ThumbnailUrls {
    let media = shown.media;
    let mut urls = ThumbnailUrls::empty();
    if !shown.has_thumbnails {
        return urls;
    }
    let Some(storage) = &media.storage_id else {
        return urls;
    };
    for kind in THUMBNAIL_TYPES {
        urls.insert(
            kind,
            api.files()
                .url(&format!("{kind}/{storage}.jpg"), shown.thumbnail()),
        );
    }
    urls
}

/// The port's kind for a media row, from the same table the SQL filter mirrors.
/// A row whose derivatives are in the store counts as having them, as its
/// thumbnail URLs do.
fn media_kind(shown: Shown<'_>) -> MediaKind {
    let row = shown.media;
    MediaKind::of(&KindInput {
        renderer: &row.renderer,
        ingester: &row.ingester,
        media_type: row.media_type.as_deref(),
        extension: row.extension.as_deref(),
        has_thumbnails: shown.has_thumbnails,
    })
}

/// `Entity\Media::getFilename`: the storage id plus the extension.
fn media_filename(media: &MediaRow) -> Option<String> {
    let storage = media.storage_id.as_ref()?;
    Some(match media.extension.as_deref() {
        Some(extension) if !extension.is_empty() => format!("{storage}.{extension}"),
        _ => storage.clone(),
    })
}

fn search_needle(params: &Params) -> Option<String> {
    params
        .get("search")
        .filter(|needle| !needle.is_empty())
        .map(str::to_lowercase)
}

fn matches_search(title: Option<&str>, needle: Option<&str>) -> bool {
    let Some(needle) = needle else {
        return true;
    };
    title
        .map(|title| title.to_lowercase().contains(needle))
        .unwrap_or(false)
}
