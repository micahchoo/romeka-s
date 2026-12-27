//! `POST` and `PUT` for `site_pages`.
//!
//! `SitePageAdapter::hydrate` sets the site (on create), the title, slug,
//! visibility, layout and layout data, then replaces the page's blocks through
//! `hydrateBlocks`. A new page with no blocks gets one `pageTitle` block. A
//! create is one transaction that also records the page as version 1 of its
//! history ([`omeka_db::repos::PageVersionRepo::create`]). Each
//! block carries a layout and its data; `JSON_FORCE_OBJECT` semantics mean an
//! empty data object is stored as an empty array, which
//! [`crate::write::body::php_json`] reproduces.

use std::collections::{BTreeSet, HashMap, HashSet};

use omeka_db::ids::{ItemId, MediaId, PageId, ResourceId, SiteId};
use omeka_db::repos::{MediaVisibility, PageVersionRepo, RelationRepo, SiteRepo};
use omeka_db::rows::{
    BlockChange, ItemRow, NewPageAttachment, NewPageBlock, NewSitePage, PageCreate, PageSave,
    PageSaveOutcome, SitePageRow,
};
use omeka_db::with_db;
use serde_json::Value;

use crate::errors::{ApiError, ValidationErrors};
use crate::messages;
use crate::read::{Api, ApiResponse, db_error, not_found, parse_id, taken_or_db_error};
use crate::revision;
use crate::routes::Operation;
use crate::write::block_carrier::CarriedBlock;
use crate::write::body::{self, Payload, php_json, ref_row};
use crate::write::fulltext;
use crate::write::resource::decide_and_save;
use crate::write::resource::not_found as ref_not_found;

pub(crate) const PAGE_CLASS: &str = "Omeka\\Entity\\SitePage";

pub(crate) const CONTROL: &[&str] = &[
    "o:title",
    "o:slug",
    "o:is_public",
    "o:layout",
    "o:layout_data",
    "o:block",
    "o:site",
    // Read only by an update, as the conflict check's claim (`crate::page_history`).
    "o:modified",
];

/// One parsed block: layout, data, optional layout data, and its raw
/// attachments (item and media ids are resolved against the database when the
/// block is stored).
pub(crate) struct Block {
    pub(crate) layout: String,
    pub(crate) data: Value,
    pub(crate) layout_data: Option<Value>,
    pub(crate) attachments: Vec<RawAttachment>,
}

/// One `o:attachment` entry as it arrived: the ids are unresolved, because
/// `SitePageAdapter::hydrateAttachments` looks the item up and checks the media
/// belongs to it.
pub(crate) struct RawAttachment {
    pub(crate) item: Option<u64>,
    pub(crate) media: Option<u64>,
    pub(crate) caption: String,
}

/// One `o:attachment` entry after [`resolve_attachments`], the shape the write
/// stores and the preview hands to the render layer.
#[derive(Debug, Clone)]
pub struct ResolvedAttachment {
    /// The item the attachment names, absent when the id resolves to no row.
    pub item: Option<ItemId>,
    /// The media the attachment names, absent unless the item was found and the
    /// media belongs to it.
    pub media: Option<MediaId>,
    /// The purified caption.
    pub caption: String,
}

pub async fn create(api: &Api<'_>, payload: &Payload) -> Result<ApiResponse, ApiError> {
    crate::write::values::collect(api, payload, CONTROL).await?;
    // `isset($data['o:site']['o:id'])`: a present value is looked up with no
    // `is_numeric` guard, so a non-numeric one is a 404 rather than a missing
    // site.
    let Some(raw_site) = payload.present_ref("o:site") else {
        return Err(validation("o:site", messages::PAGE_SITE_REQUIRED));
    };
    let Some(site_id) = ref_row(raw_site) else {
        return Err(ref_not_found("Omeka\\Entity\\Site", raw_site));
    };
    let Some(site) = with_db!(api.pool(), |db| SiteRepo::new(db)
        .get(SiteId(site_id))
        .await)
    .map_err(db_error)?
    else {
        return Err(ref_not_found("Omeka\\Entity\\Site", raw_site));
    };
    api.authorize_site_add_page(site.id, site.owner_id).await?;
    let mut blocks = parse_blocks(payload)?;
    if blocks.is_empty() {
        blocks.push(Block {
            layout: "pageTitle".to_string(),
            data: Value::Array(Vec::new()),
            layout_data: None,
            attachments: Vec::new(),
        });
    }
    carry_blocks(api, site.id, &mut blocks).await?;
    let title = payload
        .str_member("o:title")
        .unwrap_or("")
        .trim()
        .to_string();
    let slug = slug_or_auto(payload, &title);
    validate(api, None, site.id, &title, &slug).await?;
    let stored = resolve_blocks(api, &blocks).await?;
    let taken = taken_or_db_error("o:slug", messages::slug_taken(&slug));
    let new = NewSitePage {
        site_id: site.id,
        slug,
        title,
        is_public: payload.bool_member("o:is_public", true),
        layout: payload.str_member("o:layout").map(str::to_string),
        layout_data: payload.get("o:layout_data").map(php_json),
        ..NewSitePage::default()
    };
    let snapshot = crate::read::page_snapshot(api.base());
    let page = with_db!(api.pool(), |db| PageVersionRepo::new(db)
        .create(
            &PageCreate {
                page: &new,
                blocks: &stored,
                user: api.actor().user(),
            },
            &snapshot
        )
        .await)
    .map_err(taken)?;
    fulltext::reindex(api, "site_pages", ResourceId(page.id.0)).await?;
    api.read_member("site_pages", &page.id.0.to_string()).await
}

/// `PUT` and `PATCH`: authorize, parse and check as upstream does, then save in one transaction
/// that also records the new version and runs the `o:modified` conflict check
/// ([`omeka_db::repos::PageVersionRepo::save`], [`crate::page_history`]).
pub async fn update(
    api: &Api<'_>,
    raw_id: &str,
    payload: &Payload,
    partial: bool,
) -> Result<ApiResponse, ApiError> {
    crate::write::values::collect(api, payload, CONTROL).await?;
    decide_and_save(|| update_once(api, raw_id, payload, partial)).await
}

/// `None` when another write changed the page between the read and the save.
async fn update_once(
    api: &Api<'_>,
    raw_id: &str,
    payload: &Payload,
    partial: bool,
) -> Result<Option<ApiResponse>, ApiError> {
    let id = parse_id(PAGE_CLASS, raw_id)?;
    let Some(read) = with_db!(api.pool(), |db| SiteRepo::new(db)
        .get_page(PageId(id))
        .await)
    .map_err(db_error)?
    else {
        return Err(not_found(PAGE_CLASS, raw_id));
    };
    let mut page = read.clone();
    let site = with_db!(api.pool(), |db| SiteRepo::new(db).get(page.site_id).await)
        .map_err(db_error)?
        .and_then(|row| row.owner_id);
    api.authorize_site_page(Operation::Update, page.site_id, site)
        .await?;

    let saver = revision::saver(api, payload)?;
    // A document sent back whole has the date too; a named revision is the one that counts.
    let expected_modified = match saver.replaces {
        Some(_) => None,
        None => crate::page_history::loaded_modified(payload),
    };
    if !partial || payload.has("o:title") {
        page.title = payload
            .str_member("o:title")
            .unwrap_or("")
            .trim()
            .to_string();
    }
    if !partial || payload.has("o:slug") {
        page.slug = slug_or_auto(payload, &page.title);
    }
    if !partial || payload.has("o:is_public") {
        page.is_public = payload.bool_member("o:is_public", true);
    }
    if !partial || payload.has("o:layout") {
        page.layout = payload.str_member("o:layout").map(str::to_string);
    }
    if !partial || payload.has("o:layout_data") {
        page.layout_data = payload.get("o:layout_data").map(php_json);
    }
    let mut blocks = if !partial || payload.has("o:block") {
        parse_blocks(payload)?
    } else {
        Vec::new()
    };
    carry_blocks(api, page.site_id, &mut blocks).await?;
    validate(api, Some(&page), page.site_id, &page.title, &page.slug).await?;
    let stored = resolve_blocks(api, &blocks).await?;
    let change = match (partial, stored.is_empty()) {
        (false, _) => BlockChange::Replace(&stored),
        (true, true) => BlockChange::Keep,
        (true, false) => BlockChange::Append(&stored),
    };
    let snapshot = crate::read::page_snapshot(api.base());
    let outcome = with_db!(api.pool(), |db| PageVersionRepo::new(db)
        .save(
            &PageSave {
                page: &page,
                read: Some(&read),
                blocks: change,
                user: saver.user,
                expected_modified,
                replaces: saver.replaces,
            },
            &snapshot
        )
        .await);
    if outcome.as_ref().is_err_and(omeka_db::DbError::is_conflict) {
        return Ok(None);
    }
    let outcome = outcome.map_err(taken_or_db_error(
        "o:slug",
        messages::slug_taken(&page.slug),
    ))?;
    let version = match outcome {
        PageSaveOutcome::Saved { version, .. } => version,
        PageSaveOutcome::Missing => return Err(not_found(PAGE_CLASS, raw_id)),
        PageSaveOutcome::Stale {
            modified,
            saved_by,
            version,
        } => {
            return Err(revision::stale_page(api, modified, saved_by, version).await);
        }
    };
    fulltext::reindex(api, "site_pages", ResourceId(page.id.0)).await?;
    api.read_saved("site_pages", raw_id, Some(version.into()))
        .await
        .map(Some)
}

/// The blocks as a save stores them, each attachment resolved the way
/// `SitePageAdapter::hydrateAttachments` resolves it.
async fn resolve_blocks(api: &Api<'_>, blocks: &[Block]) -> Result<Vec<NewPageBlock>, ApiError> {
    let attachments = resolve_attachments(api, blocks).await?;
    Ok(blocks
        .iter()
        .zip(attachments)
        .map(|(block, attachments)| NewPageBlock {
            layout: block.layout.clone(),
            data: block.data.clone(),
            layout_data: block.layout_data.clone(),
            attachments: attachments
                .into_iter()
                .map(|attachment| NewPageAttachment {
                    item_id: attachment.item,
                    media_id: attachment.media,
                    caption: attachment.caption,
                })
                .collect(),
        })
        .collect())
}

/// Delete a page and its blocks.
///
/// `SitePage::$blocks` cascades remove (`Entity/SitePage.php:74`), and each
/// block's attachments go with it. The entity privilege is the site-editor
/// assertion (`AclFactory::addRulesForSites`): the site's owner, or a user the
/// site grants editor or admin.
pub async fn delete(api: &Api<'_>, raw_id: &str) -> Result<ApiResponse, ApiError> {
    let id = parse_id(PAGE_CLASS, raw_id)?;
    let Some(page) = with_db!(api.pool(), |db| SiteRepo::new(db)
        .get_page(PageId(id))
        .await)
    .map_err(db_error)?
    else {
        return Err(not_found(PAGE_CLASS, raw_id));
    };
    let owner = with_db!(api.pool(), |db| SiteRepo::new(db).get(page.site_id).await)
        .map_err(db_error)?
        .and_then(|row| row.owner_id);
    api.authorize_site_page(Operation::Delete, page.site_id, owner)
        .await?;
    let answer = crate::read::site_page_document(api, &page, None).await?;
    with_db!(api.pool(), |db| SiteRepo::new(db)
        .delete_page(page.id)
        .await)
    .map_err(db_error)?;
    fulltext::remove(api, "site_pages", ResourceId(page.id.0)).await?;
    Ok(answer)
}

/// `SitePageAdapter::hydrateBlocks`: every block needs a layout, and an
/// `o:data` scalar that does not decode to an array is an error. A block that
/// is no object is refused.
pub(crate) fn parse_blocks(payload: &Payload) -> Result<Vec<Block>, ApiError> {
    let entries = body::record_entries(payload.get("o:block"), "o:block")?;
    let mut blocks = Vec::with_capacity(entries.len());
    for object in entries {
        let layout = object
            .get("o:layout")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty());
        let Some(layout) = layout else {
            return Err(validation("o:block", messages::BLOCK_LAYOUT_REQUIRED));
        };
        let data = match object.get("o:data") {
            None => Value::Array(Vec::new()),
            Some(Value::String(raw)) => match serde_json::from_str::<Value>(raw) {
                Ok(Value::Object(map)) => php_json(&Value::Object(map)),
                Ok(Value::Array(items)) => Value::Array(items),
                _ => {
                    return Err(validation("o:block", messages::BLOCK_DATA_SCALAR));
                }
            },
            Some(value) => php_json(value),
        };
        blocks.push(Block {
            layout: layout.to_string(),
            data: purify_html_block(layout, data),
            layout_data: object.get("o:layout_data").map(php_json),
            attachments: parse_attachments(object)?,
        });
    }
    Ok(blocks)
}

/// `BlockLayout\Html::onHydrate` (`Site/BlockLayout/Html.php:31`): the `html`
/// layout's body passes through `Stdlib\HtmlPurifier` before it is stored, so
/// `block-layout/html.phtml` can echo it raw. No other layout purifies.
fn purify_html_block(layout: &str, data: Value) -> Value {
    if layout != "html" {
        return data;
    }
    let Value::Object(mut map) = data else {
        return data;
    };
    if let Some(Value::String(html)) = map.get("html") {
        let purified = omeka_core::purify::purify(html);
        map.insert("html".to_string(), Value::String(purified));
    }
    Value::Object(map)
}

/// Apply the Romeka carrier rule to every parsed block.
pub(super) async fn carry_blocks(
    api: &Api<'_>,
    site: SiteId,
    blocks: &mut [Block],
) -> Result<(), ApiError> {
    let mut carried: Vec<CarriedBlock<'_>> = blocks
        .iter_mut()
        .map(|block| CarriedBlock {
            site: Some(site),
            layout: &block.layout,
            data: &mut block.data,
            layout_data: &mut block.layout_data,
        })
        .collect();
    super::block_carrier::carry_blocks(api, &mut carried).await
}

/// `SitePageAdapter::hydrateAttachments` input: the entries of `o:attachment`,
/// in order, with the item and media ids unresolved. An entry that is no object
/// is refused.
fn parse_attachments(
    object: &serde_json::Map<String, Value>,
) -> Result<Vec<RawAttachment>, ApiError> {
    let entries = body::record_entries(object.get("o:attachment"), "o:attachment")?;
    Ok(entries
        .into_iter()
        .map(|entry| RawAttachment {
            // `findEntity` on the item id, with its `NotFoundException`
            // caught and read as "no item".
            item: entry
                .get("o:item")
                .and_then(body::object_id)
                .and_then(ref_row),
            // `$item->getMedia()->get($id)`, the same numeric reading.
            media: entry
                .get("o:media")
                .and_then(body::object_id)
                .and_then(ref_row),
            // `SitePageAdapter::hydrateAttachments` (`Api/Adapter/SitePageAdapter.php:326`)
            // purifies every caption.
            caption: omeka_core::purify::purify(
                entry.get("o:caption").and_then(Value::as_str).unwrap_or(""),
            ),
        })
        .collect())
}

/// Resolve the attachments of each block the way a create or save stores them, reading the items
/// and the media of all the blocks together.
///
/// A missing item is stored as a null reference (upstream catches
/// `NotFoundException` and leaves `$item` null). A media is stored only when the
/// item was found and the media belongs to it (`$item->getMedia()->get($id)`);
/// otherwise it is null. Neither case raises an error.
pub(crate) async fn resolve_attachments(
    api: &Api<'_>,
    blocks: &[Block],
) -> Result<Vec<Vec<ResolvedAttachment>>, ApiError> {
    let named = || blocks.iter().flat_map(|block| &block.attachments);
    let items: BTreeSet<ItemId> = named().filter_map(|one| one.item).map(ItemId).collect();
    let media: BTreeSet<MediaId> = named().filter_map(|one| one.media).map(MediaId).collect();
    let (items, media) = (Vec::from_iter(items), Vec::from_iter(media));
    let items: HashSet<ItemId> =
        with_db!(api.pool(), |db| RelationRepo::new(db).items(&items).await)
            .map_err(db_error)?
            .iter()
            .map(ItemRow::id)
            .collect();
    let owners: HashMap<MediaId, ItemId> = with_db!(api.pool(), |db| RelationRepo::new(db)
        .media(&media, MediaVisibility::All)
        .await)
    .map_err(db_error)?
    .iter()
    .map(|row| (row.id(), row.item_id))
    .collect();
    let resolve = |one: &RawAttachment| {
        let item = one.item.map(ItemId).filter(|id| items.contains(id));
        let media = one.media.map(MediaId);
        ResolvedAttachment {
            item,
            media: media.filter(|id| owners.get(id).is_some_and(|owner| item == Some(*owner))),
            caption: one.caption.clone(),
        }
    };
    Ok(blocks
        .iter()
        .map(|block| block.attachments.iter().map(resolve).collect())
        .collect())
}

/// `SitePageAdapter::validateEntity`.
pub(crate) async fn validate(
    api: &Api<'_>,
    existing: Option<&SitePageRow>,
    site: SiteId,
    title: &str,
    slug: &str,
) -> Result<(), ApiError> {
    let mut errors = ValidationErrors::new();
    if title.is_empty() {
        errors.insert(
            "o:title".to_string(),
            vec![messages::PAGE_TITLE_REQUIRED.to_string()],
        );
    }
    if slug.is_empty() {
        errors.insert("o:slug".to_string(), vec![messages::SLUG_EMPTY.to_string()]);
    } else if !slug
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        errors.insert(
            "o:slug".to_string(),
            vec![messages::SLUG_INVALID.to_string()],
        );
    } else {
        let taken = with_db!(api.pool(), |db| SiteRepo::new(db).list_pages(site).await)
            .map_err(db_error)?
            .into_iter()
            .any(|page| page.slug == slug && existing.map(|row| row.id) != Some(page.id));
        if taken {
            errors.insert("o:slug".to_string(), vec![messages::slug_taken(slug)]);
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(ApiError::Validation(errors))
    }
}

pub(crate) fn slug_or_auto(payload: &Payload, title: &str) -> String {
    let slug = payload.str_member("o:slug").unwrap_or("").trim();
    if !slug.is_empty() {
        return slug.to_string();
    }
    omeka_core::site::slugify(title)
}

fn validation(key: &str, message: &str) -> ApiError {
    let mut errors = ValidationErrors::new();
    errors.insert(key.to_string(), vec![message.to_string()]);
    ApiError::Validation(errors)
}
