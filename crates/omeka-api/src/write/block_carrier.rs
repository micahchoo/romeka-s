//! The Romeka carrier on a block's way to storage: the one-way rule at write.
//!
//! A block's Romeka settings live in `o:layout_data.romeka` (`docs/compat.md`,
//! "Site pages: the one-way rule"). On a write, what upstream reads is derived
//! from them here:
//!
//! - a Romeka block stored as `html` gets its plain rendering regenerated into
//!   `o:data.html`, with `plain_hash` recording it;
//! - an IIIF image whose source is a site media gets that media's Image API
//!   address as `o:data.image_url`, so upstream opens the same image.
//!
//! Any visitor reads the plain rendering and the stored address, so both
//! leave out a media that is private, or whose item is private. The write
//! does not refuse it: the reference stays in the settings, and the rich
//! render shows it to a visitor who may see it. Refusing would block every
//! later save of a page whose media became private after it was chosen.

use std::collections::HashMap;

use omeka_core::ids::MediaId;
use omeka_core::site::{RomkaCarrier, Slug};
use omeka_db::ids::{AssetId, ItemId, PageId, PropertyId, ResourceId, SiteId};
use omeka_db::repos::{AssetRepo, MediaVisibility, RelationRepo, SiteRepo, SiteSettingRepo};
use omeka_db::rows::{AssetRow, ItemRow, MediaRow, ValueRow};
use omeka_db::with_db;
use omeka_site::blocks::BlockLayout;
use omeka_site::blocks::iiif_image::{IiifImage, media_info_path};
use omeka_site::blocks::romeka::{
    self, ItemSelection, PlainImage, PlainItem, PlainRefs, PlainValue,
};
use omeka_site::i18n::Locale;
use omeka_site::slug::{page_url, resource_show_url};
use serde_json::Value;

use crate::errors::ApiError;
use crate::read::{Api, db_error};

/// Any visitor reads what is stored, so a private record is left out whoever saves the page.
const VISITOR: MediaVisibility = MediaVisibility::Actor(None);

/// The Romeka carrier rule for one block on its way to storage.
///
/// An `html` block whose `o:layout_data.romeka` names a registered Romeka block
/// has `o:data.html` regenerated from that block's plain renderer, `plain_hash`
/// set to the hash of what was stored and `v` set to
/// [`romeka::CARRIER_VERSION`], which migrates a version 1 hash on its first
/// save. A stored hash that does not vouch for `o:data.html` is an edit made
/// outside this product: the write keeps that edit and leaves the hash alone.
///
/// The preview route reuses this function, so a preview renders the same plain
/// rendering a save would store. `site` is `None` for the welcome page of a
/// site not yet stored: no block can name a page of that site.
pub async fn carry_block(
    api: &Api<'_>,
    site: Option<SiteId>,
    layout: &str,
    data: Value,
    layout_data: Option<Value>,
) -> Result<(Value, Option<Value>), ApiError> {
    let Some(layout_data) = layout_data else {
        return Ok((data, None));
    };
    let Some(carrier) = layout_data.get("romeka").and_then(RomkaCarrier::parse) else {
        return Ok((data, Some(layout_data)));
    };
    // The plain rendering resolves property terms (a media's alt text among
    // them), which a read-shaped catalog has not loaded.
    api.fill_catalog().await?;
    let media = public_media(api, layout, &carrier).await?;
    if layout == IiifImage.name() {
        let names_media = !romeka::media_refs(layout, &carrier).is_empty();
        return Ok((
            with_image_url(api, data, names_media, &media),
            Some(layout_data),
        ));
    }
    if layout != "html" {
        return Ok((data, Some(layout_data)));
    }
    let stored = data.get("html").and_then(Value::as_str).unwrap_or("");
    if !romeka::needs_plain(&carrier, stored) {
        return Ok((data, Some(layout_data)));
    }
    let refs = plain_refs(api, site, &carrier, &media).await?;
    let Some(plain) = romeka::plain_for(&carrier, &refs) else {
        return Ok((data, Some(layout_data)));
    };
    let hash = romeka::plain_hash(&plain);
    let mut data_object = match data {
        Value::Object(map) => map,
        _ => serde_json::Map::new(),
    };
    data_object.insert("html".to_string(), Value::String(plain));
    let mut layout_object = match layout_data {
        Value::Object(map) => map,
        _ => serde_json::Map::new(),
    };
    if let Some(Value::Object(romeka_object)) = layout_object.get_mut("romeka") {
        romeka_object.insert("plain_hash".to_string(), Value::String(hash));
        romeka_object.insert("v".to_string(), Value::from(romeka::CARRIER_VERSION));
    }
    Ok((
        Value::Object(data_object),
        Some(Value::Object(layout_object)),
    ))
}

/// The media the carrier's block renders that any visitor may see, read from
/// the database. A media that no longer exists, or that is private or on a
/// private item, is skipped, so the plain rendering leaves it out.
async fn public_media(
    api: &Api<'_>,
    layout: &str,
    carrier: &RomkaCarrier,
) -> Result<Vec<(MediaId, MediaRow)>, ApiError> {
    let refs = romeka::media_refs(layout, carrier);
    let rows = visible_media(api, refs.iter().map(|id| id.get().into()).collect()).await?;
    Ok(refs
        .into_iter()
        .filter_map(|id| Some((id, rows.get(&id.get().into())?.clone())))
        .collect())
}

/// The media among `ids` that any visitor may see, with their items.
async fn visible_media(
    api: &Api<'_>,
    ids: Vec<omeka_db::ids::MediaId>,
) -> Result<HashMap<omeka_db::ids::MediaId, MediaRow>, ApiError> {
    let rows = with_db!(api.pool(), |db| RelationRepo::new(db)
        .media(&ids, VISITOR)
        .await)
    .map_err(db_error)?;
    Ok(rows.into_iter().map(|row| (row.id(), row)).collect())
}

/// The IIIF image's `o:data` with `image_url` set to the chosen site media's
/// Image API address on this server, unchanged for an image URL source.
///
/// A chosen media no visitor may see stores the empty address, on which
/// upstream renders nothing.
fn with_image_url(
    api: &Api<'_>,
    data: Value,
    names_media: bool,
    media: &[(MediaId, MediaRow)],
) -> Value {
    if !names_media {
        return data;
    }
    let address = media.first().map_or_else(String::new, |(id, _)| {
        format!("{}{}", api.base().as_str(), media_info_path(*id))
    });
    let mut object = match data {
        Value::Object(map) => map,
        _ => serde_json::Map::new(),
    };
    object.insert("image_url".to_string(), Value::String(address));
    Value::Object(object)
}

/// The file path under `/files/` of the image a Romeka setting shows for a
/// media: its large rendition, or its original when it is an image with no
/// renditions. `None` for a media with no image to show.
#[must_use]
pub fn media_image_path(row: &MediaRow) -> Option<String> {
    let storage = row.storage_id.as_deref().filter(|id| !id.is_empty())?;
    if row.has_thumbnails {
        return Some(format!("large/{storage}.jpg"));
    }
    let is_image = row
        .media_type
        .as_deref()
        .is_some_and(|kind| kind.starts_with("image/"));
    if !row.has_original || !is_image {
        return None;
    }
    Some(match row.extension.as_deref() {
        Some(extension) if !extension.is_empty() => format!("original/{storage}.{extension}"),
        _ => format!("original/{storage}"),
    })
}

/// The references a carrier's plain rendering reads: its background asset or
/// media, its call-to-action pages and the items it selects.
///
/// The file URLs are relative to the origin (`/files/...`) so the stored plain
/// html keeps working when the page is copied to an upstream installation at
/// another origin.
async fn plain_refs(
    api: &Api<'_>,
    site: Option<SiteId>,
    carrier: &RomkaCarrier,
    media: &[(MediaId, MediaRow)],
) -> Result<PlainRefs, ApiError> {
    let mut refs = PlainRefs::new();
    for id in romeka::asset_refs(carrier) {
        if let Some(row) = with_db!(api.pool(), |db| AssetRepo::new(db)
            .get(AssetId::from(id.get()))
            .await)
        .map_err(db_error)?
        {
            // Every Romka block that names an asset shows it as an image, so a
            // stored file of another kind is left out of the plain rendering
            // rather than named by an `<img>` that cannot draw it.
            if !omeka_site::view::AssetKind::of_media_type(&row.media_type).is_image() {
                continue;
            }
            refs = refs.asset(
                id,
                format!("/files/{}", asset_file_path(&row)),
                row.alt_text.clone().unwrap_or_default(),
            );
        }
    }
    let selection = romeka::items(carrier);
    let alt = if media.is_empty() && selection.is_none() {
        None
    } else {
        crate::settings::alt_text_property(api.pool(), api.catalog())
            .await
            .map_err(db_error)?
    };
    for (id, row) in media {
        if let Some(image) = plain_image(api, alt, row).await? {
            refs = refs.media(*id, image.url, image.alt);
        }
    }
    let Some(site) = site else {
        return Ok(refs);
    };
    let Some(site_row) =
        with_db!(api.pool(), |db| SiteRepo::new(db).get(site).await).map_err(db_error)?
    else {
        return Ok(refs);
    };
    let Ok(site_slug) = Slug::parse(&site_row.slug) else {
        return Ok(refs);
    };
    if let Some(Value::String(tag)) = with_db!(api.pool(), |db| SiteSettingRepo::new(db)
        .get(site, "locale")
        .await)
    .map_err(db_error)?
    {
        refs = refs.locale(Locale::parse(&tag));
    }
    for id in romeka::page_refs(carrier) {
        let Some(row) = with_db!(api.pool(), |db| SiteRepo::new(db)
            .get_page(PageId(id.get()))
            .await)
        .map_err(db_error)?
        else {
            continue;
        };
        if row.site_id != site {
            continue;
        }
        if let Ok(slug) = Slug::parse(&row.slug) {
            refs = refs.page(id, page_url(&site_slug, &slug));
        }
    }
    if let Some(selection) = selection {
        for item in plain_items(api, site, &site_slug, selection, alt).await? {
            refs = refs.item(item);
        }
    }
    Ok(refs)
}

/// The selected items a plain rendering lists, each with its public title and
/// values, the image of its main media and its values in the site's location field.
///
/// The plain html is public, so only public items, public values and public
/// media are listed, whoever saves the page.
async fn plain_items(
    api: &Api<'_>,
    site: SiteId,
    site_slug: &Slug,
    selection: ItemSelection,
    alt: Option<PropertyId>,
) -> Result<Vec<PlainItem>, ApiError> {
    let term = with_db!(api.pool(), |db| SiteSettingRepo::new(db)
        .get(site, "romeka_location_property")
        .await)
    .map_err(db_error)?;
    api.fill_catalog().await?;
    let location = term
        .as_ref()
        .and_then(Value::as_str)
        .and_then(|term| api.catalog().property_id(term));
    let rows: Vec<ItemRow> = match selection {
        ItemSelection::Picked(ids) => {
            let ids: Vec<ItemId> = ids.iter().map(|id| ItemId(id.get())).collect();
            let found = with_db!(api.pool(), |db| RelationRepo::new(db).items(&ids).await)
                .map_err(db_error)?;
            let found: HashMap<ItemId, ItemRow> =
                found.into_iter().map(|row| (row.id(), row)).collect();
            ids.iter().filter_map(|id| found.get(id).cloned()).collect()
        }
        ItemSelection::Query(query) => {
            let search = ItemSelection::browse_query(
                &query,
                omeka_core::ids::SiteId::new(site.0),
                ItemSelection::LIMIT,
            );
            let params = crate::read::params::Params::from_decoded(search.query);
            crate::read::query_rows(api, &params).await?
        }
    };
    let mut rows: Vec<ItemRow> = rows
        .into_iter()
        .filter(|row| row.resource.is_public)
        .take(ItemSelection::LIMIT)
        .collect();
    let ids: Vec<ResourceId> = rows.iter().map(|row| row.resource.id).collect();
    let replaced: HashMap<ResourceId, Option<String>> =
        with_db!(api.pool(), |db| RelationRepo::new(db)
            .hidden_titles(&ids, VISITOR)
            .await)
        .map_err(db_error)?
        .into_iter()
        .collect();
    let mut values: HashMap<ResourceId, Vec<ValueRow>> = HashMap::new();
    for value in with_db!(api.pool(), |db| RelationRepo::new(db)
        .values_of(&ids, VISITOR)
        .await)
    .map_err(db_error)?
    {
        values.entry(value.resource_id).or_default().push(value);
    }
    let main = main_media(api, &rows).await?;
    let mut items = Vec::new();
    for row in &mut rows {
        if let Some(public) = replaced.get(&row.resource.id) {
            row.resource.title.clone_from(public);
        }
        let values = values.get(&row.resource.id).map_or(&[][..], Vec::as_slice);
        let mut item = plain_item(api, site_slug, row, location, values);
        if let Some(media) = main.get(&row.id()) {
            item.image = plain_image(api, alt, media).await?;
        }
        items.push(item);
    }
    Ok(items)
}

/// One public item, holding its public title, with its public `values`, as a plain rendering
/// reads it.
fn plain_item(
    api: &Api<'_>,
    site_slug: &Slug,
    row: &ItemRow,
    location: Option<PropertyId>,
    values: &[ValueRow],
) -> PlainItem {
    let id = omeka_core::ids::ItemId::new(row.id().0);
    let mut item = PlainItem::new(
        id,
        row.resource
            .title
            .clone()
            .unwrap_or_else(|| omeka_site::i18n::EN.untitled.to_string()),
        resource_show_url(site_slug, "item", row.id().0),
    );
    for value in values {
        let Some(text) = value.value.clone().or_else(|| value.uri.clone()) else {
            continue;
        };
        if Some(value.property_id) == location {
            item.places.push(text.clone());
        }
        if let Some(property) = api.catalog().property(value.property_id) {
            item.values.push(PlainValue {
                term: property.term.clone(),
                label: property.label.clone(),
                text,
            });
        }
    }
    item
}

/// The main media of each public item: its primary media, or else its first public one.
async fn main_media(
    api: &Api<'_>,
    rows: &[ItemRow],
) -> Result<HashMap<ItemId, MediaRow>, ApiError> {
    // The stored primary media can belong to another item.
    let primary = rows.iter().filter_map(|row| row.primary_media_id).collect();
    let primary = visible_media(api, primary).await?;
    let mut main: HashMap<ItemId, MediaRow> = rows
        .iter()
        .filter_map(|row| Some((row.id(), primary.get(&row.primary_media_id?)?.clone())))
        .collect();
    let rest: Vec<ItemId> = rows
        .iter()
        .map(ItemRow::id)
        .filter(|id| !main.contains_key(id))
        .collect();
    let first = with_db!(api.pool(), |db| RelationRepo::new(db)
        .first_media_of_items(&rest, VISITOR)
        .await)
    .map_err(db_error)?;
    main.extend(first.into_iter().map(|media| (media.item_id, media)));
    Ok(main)
}

/// The image a plain rendering shows for a media, `None` when the media has none. `alt` is the
/// property that describes a media without an alt text.
async fn plain_image(
    api: &Api<'_>,
    alt: Option<PropertyId>,
    media: &MediaRow,
) -> Result<Option<PlainImage>, ApiError> {
    let Some(path) = media_image_path(media) else {
        return Ok(None);
    };
    Ok(Some(PlainImage {
        url: format!("/files/{path}"),
        alt: crate::settings::media_alt_text_on(api.pool(), alt, media, VISITOR)
            .await
            .map_err(db_error)?
            .unwrap_or_default(),
    }))
}

/// `File\Store\Local::getUri`'s storage path for an asset: `asset/<name>` with
/// the extension when the row has one.
fn asset_file_path(row: &AssetRow) -> String {
    match row.extension.as_deref() {
        Some(extension) if !extension.is_empty() => {
            format!("asset/{}.{extension}", row.storage_id)
        }
        _ => format!("asset/{}", row.storage_id),
    }
}
