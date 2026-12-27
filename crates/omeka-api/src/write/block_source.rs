//! What the plain renderings of page blocks show of other records, read together.
//!
//! [`BlockSource::load`] reads the items, media, assets, pages and settings that any number of
//! blocks name. The number of statements depends on the kinds of records, not on the number of
//! blocks or pages: one more only for each distinct query, and for each further [`IDS`] records.
//!
//! Any visitor reads what is made from it, so it holds public records, public values and public
//! titles only, whoever asks.

use std::collections::{BTreeSet, HashMap};

use omeka_core::ids::MediaId as BlockMediaId;
use omeka_core::site::{RomkaCarrier, Slug};
use omeka_db::ids::{AssetId, ItemId, MediaId, PageId, PropertyId, ResourceId, SiteId};
use omeka_db::repos::{AssetRepo, MediaVisibility, RelationRepo, SiteRepo, SiteSettingRepo};
use omeka_db::rows::{AssetRow, ItemRow, MediaRow, SitePageRow, ValueRow};
use omeka_db::with_db;
use omeka_site::blocks::romeka::{
    self, ItemSelection, PlainImage, PlainItem, PlainRefs, PlainValue,
};
use omeka_site::i18n::Locale;
use omeka_site::slug::{page_url, resource_show_url};
use serde_json::Value;

use super::block_carrier::media_image_path;
use crate::errors::ApiError;
use crate::read::{Api, db_error};

const VISITOR: MediaVisibility = MediaVisibility::Actor(None);

/// The ids one statement names.
const IDS: usize = 1000;

const LOCALE: &str = "locale";
const LOCATION: &str = "romeka_location_property";

/// The records that blocks name, by id. A record that is gone or that no visitor may see is absent.
#[derive(Default)]
pub(super) struct BlockSource {
    /// The first query that was refused. Its items are absent.
    pub(super) refused: Option<ApiError>,
    sites: HashMap<SiteId, SiteFacts>,
    pages: HashMap<PageId, SitePageRow>,
    assets: HashMap<AssetId, PlainImage>,
    media: HashMap<MediaId, MediaRow>,
    /// The image of each media in `media` that has one.
    images: HashMap<MediaId, PlainImage>,
    /// Each item under its public title.
    items: HashMap<ItemId, ItemRow>,
    values: HashMap<ResourceId, Vec<ValueRow>>,
    main_media: HashMap<ItemId, MediaId>,
    queries: HashMap<(SiteId, String), Vec<ItemId>>,
}

/// What a site gives the blocks on its pages.
struct SiteFacts {
    slug: Slug,
    locale: Option<Locale>,
    /// The property that holds the place of an item.
    location: Option<PropertyId>,
}

/// The ids that blocks name.
#[derive(Default)]
struct Named {
    sites: BTreeSet<SiteId>,
    pages: BTreeSet<PageId>,
    assets: BTreeSet<AssetId>,
    media: BTreeSet<MediaId>,
    picked: BTreeSet<ItemId>,
    queries: BTreeSet<(SiteId, String)>,
}

impl Named {
    fn collect<'c>(
        blocks: impl Iterator<Item = (Option<SiteId>, &'c str, &'c RomkaCarrier)>,
    ) -> Self {
        let mut named = Self::default();
        for (site, layout, carrier) in blocks {
            let assets = romeka::asset_refs(carrier);
            named
                .assets
                .extend(assets.into_iter().map(|id| AssetId::from(id.get())));
            let media = romeka::media_refs(layout, carrier);
            named
                .media
                .extend(media.into_iter().map(|id| MediaId::from(id.get())));
            let Some(site) = site else {
                continue;
            };
            named.sites.insert(site);
            let pages = romeka::page_refs(carrier);
            named
                .pages
                .extend(pages.into_iter().map(|id| PageId(id.get())));
            match romeka::items(carrier) {
                Some(ItemSelection::Picked(ids)) => {
                    named
                        .picked
                        .extend(ids.into_iter().map(|id| ItemId(id.get())));
                }
                Some(ItemSelection::Query(query)) => {
                    named.queries.insert((site, query));
                }
                None => {}
            }
        }
        named
    }
}

impl BlockSource {
    /// Read what the carriers name, each with the site of its page and the layout it is stored
    /// under.
    pub(super) async fn load<'c>(
        api: &Api<'_>,
        blocks: impl Iterator<Item = (Option<SiteId>, &'c str, &'c RomkaCarrier)>,
    ) -> Result<Self, ApiError> {
        let named = Named::collect(blocks);
        let mut source = Self::default();
        let shows_items = !named.picked.is_empty() || !named.queries.is_empty();
        if shows_items || !named.media.is_empty() {
            // A read-shaped catalog has not loaded the property terms.
            api.fill_catalog().await?;
        }
        source.read_sites(api, &named.sites).await?;
        source.read_pages(api, &named.pages).await?;
        source.read_assets(api, &named.assets).await?;
        if shows_items {
            source.read_items(api, named.picked, named.queries).await?;
        }
        source.read_media(api, named.media).await?;
        source.read_values(api).await?;
        Ok(source)
    }

    async fn read_sites(&mut self, api: &Api<'_>, ids: &BTreeSet<SiteId>) -> Result<(), ApiError> {
        for ids in chunks(ids) {
            let rows = with_db!(api.pool(), |db| SiteRepo::new(db).get_many(&ids).await)
                .map_err(db_error)?;
            let mut settings = HashMap::new();
            for row in with_db!(api.pool(), |db| SiteSettingRepo::new(db)
                .of_sites(&ids, &[LOCALE, LOCATION])
                .await)
            .map_err(db_error)?
            {
                settings.insert((row.site_id, row.id), row.value);
            }
            let text = |site: SiteId, key: &str| {
                settings
                    .get(&(site, key.to_string()))
                    .and_then(Value::as_str)
            };
            for row in rows {
                let Ok(slug) = Slug::parse(&row.slug) else {
                    continue;
                };
                let facts = SiteFacts {
                    slug,
                    locale: text(row.id, LOCALE).map(Locale::parse),
                    location: text(row.id, LOCATION)
                        .and_then(|term| api.catalog().property_id(term)),
                };
                self.sites.insert(row.id, facts);
            }
        }
        Ok(())
    }

    async fn read_pages(&mut self, api: &Api<'_>, ids: &BTreeSet<PageId>) -> Result<(), ApiError> {
        for ids in chunks(ids) {
            let rows = with_db!(api.pool(), |db| SiteRepo::new(db).get_pages(&ids).await)
                .map_err(db_error)?;
            self.pages.extend(rows.into_iter().map(|row| (row.id, row)));
        }
        Ok(())
    }

    /// Every Romeka block that names an asset shows it as an image, so a stored file of another
    /// kind is left out rather than named by an `<img>` that cannot draw it.
    async fn read_assets(
        &mut self,
        api: &Api<'_>,
        ids: &BTreeSet<AssetId>,
    ) -> Result<(), ApiError> {
        for ids in chunks(ids) {
            let rows = with_db!(api.pool(), |db| AssetRepo::new(db).get_many(&ids).await)
                .map_err(db_error)?;
            for row in rows {
                if omeka_site::view::AssetKind::of_media_type(&row.media_type).is_image() {
                    let image = PlainImage {
                        url: format!("/files/{}", asset_file_path(&row)),
                        alt: row.alt_text.clone().unwrap_or_default(),
                    };
                    self.assets.insert(row.id, image);
                }
            }
        }
        Ok(())
    }

    /// The public items that were picked or that a query finds, under their public titles.
    async fn read_items(
        &mut self,
        api: &Api<'_>,
        picked: BTreeSet<ItemId>,
        queries: BTreeSet<(SiteId, String)>,
    ) -> Result<(), ApiError> {
        for ids in chunks(&picked) {
            let rows = with_db!(api.pool(), |db| RelationRepo::new(db).items(&ids).await)
                .map_err(db_error)?;
            let public = rows.into_iter().filter(|row| row.resource.is_public);
            self.items.extend(public.map(|row| (row.id(), row)));
        }
        for (site, query) in queries {
            let search = ItemSelection::browse_query(
                &query,
                omeka_core::ids::SiteId::new(site.0),
                ItemSelection::LIMIT,
            );
            let params = crate::read::params::Params::from_decoded(search.query);
            let rows = match crate::read::query_rows(api, &params).await {
                Ok(rows) => rows,
                Err(error) => {
                    self.refused.get_or_insert(error);
                    continue;
                }
            };
            let mut found = Vec::new();
            for row in rows
                .into_iter()
                .filter(|row| row.resource.is_public)
                .take(ItemSelection::LIMIT)
            {
                found.push(row.id());
                self.items.insert(row.id(), row);
            }
            self.queries.insert((site, query), found);
        }
        let ids: BTreeSet<ResourceId> = self.items.values().map(|row| row.resource.id).collect();
        for ids in chunks(&ids) {
            for (id, public) in with_db!(api.pool(), |db| RelationRepo::new(db)
                .hidden_titles(&ids, VISITOR)
                .await)
            .map_err(db_error)?
            {
                if let Some(row) = self.items.get_mut(&ItemId(id.0)) {
                    row.resource.title = public;
                }
            }
        }
        Ok(())
    }

    /// The media that blocks name, and the main media of each item: its primary media, or else its
    /// first public one.
    async fn read_media(
        &mut self,
        api: &Api<'_>,
        mut named: BTreeSet<MediaId>,
    ) -> Result<(), ApiError> {
        // The stored primary media can belong to another item.
        named.extend(self.items.values().filter_map(|row| row.primary_media_id));
        for ids in chunks(&named) {
            let rows = with_db!(api.pool(), |db| RelationRepo::new(db)
                .media(&ids, VISITOR)
                .await)
            .map_err(db_error)?;
            self.media
                .extend(rows.into_iter().map(|row| (row.id(), row)));
        }
        let mut rest = BTreeSet::new();
        for row in self.items.values() {
            match row
                .primary_media_id
                .filter(|id| self.media.contains_key(id))
            {
                Some(primary) => {
                    self.main_media.insert(row.id(), primary);
                }
                None => {
                    rest.insert(row.id());
                }
            }
        }
        for ids in chunks(&rest) {
            for row in with_db!(api.pool(), |db| RelationRepo::new(db)
                .first_media_of_items(&ids, VISITOR)
                .await)
            .map_err(db_error)?
            {
                self.main_media.insert(row.item_id, row.id());
                self.media.insert(row.id(), row);
            }
        }
        Ok(())
    }

    /// The public values of the items, and of the media whose alt text is one of them.
    async fn read_values(&mut self, api: &Api<'_>) -> Result<(), ApiError> {
        if self.media.is_empty() && self.items.is_empty() {
            return Ok(());
        }
        let alt = if self.media.is_empty() {
            None
        } else {
            crate::settings::alt_text_property(api.pool(), api.catalog())
                .await
                .map_err(db_error)?
        };
        let has_no_text = |row: &&MediaRow| row.alt_text.as_deref().is_none_or(str::is_empty);
        let described = self.media.values().filter(|_| alt.is_some());
        let ids: BTreeSet<ResourceId> = described
            .filter(has_no_text)
            .map(|row| row.resource.id)
            .chain(self.items.values().map(|row| row.resource.id))
            .collect();
        for ids in chunks(&ids) {
            for value in with_db!(api.pool(), |db| RelationRepo::new(db)
                .values_of(&ids, VISITOR)
                .await)
            .map_err(db_error)?
            {
                self.values
                    .entry(value.resource_id)
                    .or_default()
                    .push(value);
            }
        }
        for (id, row) in &self.media {
            let Some(path) = media_image_path(row) else {
                continue;
            };
            let values = self.values_of(row.resource.id);
            let image = PlainImage {
                url: format!("/files/{path}"),
                alt: crate::settings::alt_text_from(row, alt, values).unwrap_or_default(),
            };
            self.images.insert(*id, image);
        }
        Ok(())
    }

    fn values_of(&self, id: ResourceId) -> &[ValueRow] {
        self.values.get(&id).map_or(&[], Vec::as_slice)
    }

    /// Whether a visitor may see the media.
    pub(super) fn shows_media(&self, id: BlockMediaId) -> bool {
        self.media.contains_key(&MediaId::from(id.get()))
    }

    /// The references the plain rendering of one `html` block reads: its images, its
    /// call-to-action pages and the items it selects.
    ///
    /// The file URLs are relative to the origin (`/files/...`) so the stored plain html keeps
    /// working when the page is copied to an upstream installation at another origin.
    pub(super) fn refs(
        &self,
        api: &Api<'_>,
        site: Option<SiteId>,
        carrier: &RomkaCarrier,
    ) -> PlainRefs {
        let mut refs = PlainRefs::new();
        for id in romeka::asset_refs(carrier) {
            if let Some(image) = self.assets.get(&AssetId::from(id.get())) {
                refs = refs.asset(id, image.url.clone(), image.alt.clone());
            }
        }
        for id in romeka::media_refs("html", carrier) {
            if let Some(image) = self.images.get(&MediaId::from(id.get())) {
                refs = refs.media(id, image.url.clone(), image.alt.clone());
            }
        }
        let Some((site, facts)) = site.and_then(|id| Some((id, self.sites.get(&id)?))) else {
            return refs;
        };
        if let Some(locale) = facts.locale {
            refs = refs.locale(locale);
        }
        for id in romeka::page_refs(carrier) {
            let page = self.pages.get(&PageId(id.get()));
            if let Some(page) = page.filter(|page| page.site_id == site)
                && let Ok(slug) = Slug::parse(&page.slug)
            {
                refs = refs.page(id, page_url(&facts.slug, &slug));
            }
        }
        let selected = match romeka::items(carrier) {
            Some(ItemSelection::Picked(ids)) => ids.iter().map(|id| ItemId(id.get())).collect(),
            Some(ItemSelection::Query(query)) => self
                .queries
                .get(&(site, query))
                .cloned()
                .unwrap_or_default(),
            None => Vec::new(),
        };
        let shown = selected.iter().filter_map(|id| self.items.get(id));
        for row in shown.take(ItemSelection::LIMIT) {
            refs = refs.item(self.item(api, facts, row));
        }
        refs
    }

    /// One item as a plain rendering lists it: its title and values, the image of its main media
    /// and its values in the site's location field.
    fn item(&self, api: &Api<'_>, site: &SiteFacts, row: &ItemRow) -> PlainItem {
        let id = row.id();
        let title = row.resource.title.clone();
        let mut item = PlainItem::new(
            omeka_core::ids::ItemId::new(id.0),
            title.unwrap_or_else(|| omeka_site::i18n::EN.untitled.to_string()),
            resource_show_url(&site.slug, "item", id.0),
        );
        let main = self.main_media.get(&id);
        item.image = main.and_then(|media| self.images.get(media)).cloned();
        for value in self.values_of(row.resource.id) {
            let Some(text) = value.value.clone().or_else(|| value.uri.clone()) else {
                continue;
            };
            if Some(value.property_id) == site.location {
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
}

/// The ids in lists that one statement takes.
fn chunks<T: Copy>(ids: &BTreeSet<T>) -> Vec<Vec<T>> {
    let ids: Vec<T> = ids.iter().copied().collect();
    ids.chunks(IDS).map(<[T]>::to_vec).collect()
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
