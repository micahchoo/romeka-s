//! The search snapshot a page render reads.
//!
//! [`crate::site::load::Loader`] is async and `ResourceProvider` is synchronous,
//! so the blocks' searches run before rendering and land in [`LoadedResources`].
//! A block's `ctx.resources.search(kind, query)` looks its own entry up by
//! equality, so [`load_blocks`] must build exactly the query the block builds:
//! the browse preview's comes from the block's own `search`, and the
//! list-of-sites mirror below cites the block it copies.
//!
//! The snapshot reads the site id, the settings and the request query directly
//! rather than through a `RenderContext`, because a `RenderContext` borrows a
//! `&dyn ResourceProvider` and holding one across an `await` makes the handler
//! future non-`Send`.
//!
//! The item-with-metadata and media blocks read their content from
//! `site_block_attachment`, so the snapshot carries each block's attachments
//! together with the item views and media refs they resolve to. The asset block
//! reads its `data` list and a block's `layout_data` names a background asset
//! (`background_image_asset`), so the snapshot also carries the assets those
//! name, keyed by id for the synchronous [`ResourceProvider::read_asset`].
//! A block's Romeka settings may name a media (the hero's background, the IIIF
//! image's source); the snapshot carries the image of each one the visitor may
//! see, for [`ResourceProvider::read_image`].

use omeka_core::ids::{AssetId, BlockId, MediaId, PageId, SiteId};
use omeka_core::resource::ResourceKind;
use omeka_core::site::{BlockData, ListOfSitesData, SitePage};
use omeka_db::ids as db;
use omeka_db::repos::{AssetRepo, RelationRepo, SiteBlockAttachmentRepo};
use omeka_db::rows::AssetRow;
use omeka_db::with_db;
use omeka_site::blocks::romeka::ItemSelection;
use omeka_site::blocks::{browse_preview, list_of_pages};
use omeka_site::settings::SiteSettings;
use omeka_site::theme::tokens::ThemeSettings;
use omeka_site::view::{
    AssetKind, AssetView, AttachmentRef, BrowseQuery, MediaRef, PageCard, ResourcePage,
    ResourceProvider, ResourceView, SiteQuery, SiteSearch, SiteSort, Thumbnail,
};

use omeka_api::write::block_carrier::media_image_path;
use omeka_api::write::site_pages::ResolvedAttachment;
use omeka_media::store::{Download, FileKind, FileUrls};

use super::load::{BlockItems, Loader, asset_storage_path, media_options, thumbnail_for_asset};
use omeka_db::{DbError, DbPool};

/// The searches a page's blocks will run, keyed for the synchronous lookup, and
/// the resources the attachment blocks will read.
#[derive(Debug, Default)]
pub(crate) struct LoadedResources {
    searches: Vec<(ResourceKind, BrowseQuery, ResourcePage)>,
    sites: Vec<(SiteQuery, SiteSearch)>,
    attachments: Vec<(BlockId, Vec<AttachmentRef>)>,
    resources: Vec<(ResourceKind, u64, ResourceView)>,
    media: Vec<(MediaId, MediaRef)>,
    assets: Vec<(AssetId, AssetView)>,
    page_cards: Vec<(PageId, PageCard)>,
    images: Vec<(MediaId, Thumbnail)>,
}

impl ResourceProvider for LoadedResources {
    fn search(&self, kind: ResourceKind, query: &BrowseQuery) -> ResourcePage {
        self.searches
            .iter()
            .find(|(stored_kind, stored_query, _)| *stored_kind == kind && stored_query == query)
            .map(|(_, _, page)| page.clone())
            .unwrap_or_default()
    }

    fn search_sites(&self, query: &SiteQuery) -> SiteSearch {
        self.sites
            .iter()
            .find(|(stored, _)| stored == query)
            .map(|(_, search)| search.clone())
            .unwrap_or_default()
    }

    fn read(&self, kind: ResourceKind, id: u64) -> Option<ResourceView> {
        self.resources
            .iter()
            .find(|(stored_kind, stored_id, _)| *stored_kind == kind && *stored_id == id)
            .map(|(_, _, view)| view.clone())
    }

    fn read_media(&self, id: MediaId) -> Option<MediaRef> {
        self.media
            .iter()
            .find(|(stored, _)| *stored == id)
            .map(|(_, media)| media.clone())
    }

    fn read_asset(&self, id: AssetId) -> Option<AssetView> {
        self.assets
            .iter()
            .find(|(stored, _)| *stored == id)
            .map(|(_, view)| view.clone())
    }

    fn read_image(&self, id: MediaId) -> Option<Thumbnail> {
        self.images
            .iter()
            .find(|(stored, _)| *stored == id)
            .map(|(_, image)| image.clone())
    }

    fn attachments(&self, block: BlockId) -> Vec<AttachmentRef> {
        self.attachments
            .iter()
            .find(|(stored, _)| *stored == block)
            .map(|(_, rows)| rows.clone())
            .unwrap_or_default()
    }

    fn page_card(&self, page: PageId) -> Option<PageCard> {
        self.page_cards
            .iter()
            .find(|(stored, _)| *stored == page)
            .map(|(_, card)| card.clone())
    }
}

/// What the frame around every page of a site shows, its logo and its banner, and the address of
/// its favicon, read in one statement. A picture slot shows only an image, so another kind of
/// asset is left out here, and a block that links it reads its size.
pub(crate) async fn load_frame(
    pool: &DbPool,
    files: &FileUrls,
    theme_settings: &ThemeSettings,
    favicon: Option<&str>,
) -> Result<(LoadedResources, Option<String>), DbError> {
    let favicon = favicon.and_then(|raw| raw.trim().parse::<u64>().ok());
    let shown = [theme_settings.logo, theme_settings.banner];
    let ids: Vec<db::AssetId> = shown
        .into_iter()
        .chain([favicon])
        .flatten()
        .map(db::AssetId::from)
        .collect();
    let rows = with_db!(pool, |dbp| AssetRepo::new(dbp).get_many(&ids).await)?;
    let favicon_url = rows
        .iter()
        .find(|row| Some(row.id.0) == favicon)
        .map(|row| thumbnail_for_asset(files, row).url);
    let assets = rows
        .iter()
        .filter(|row| shown.contains(&Some(row.id.0)))
        .filter(|row| AssetKind::of_media_type(&row.media_type).is_image())
        .map(|row| (AssetId::new(row.id.0), asset_view(files, row, None)))
        .collect();
    let frame = LoadedResources {
        assets,
        ..LoadedResources::default()
    };
    Ok((frame, favicon_url))
}

/// Run every search a page's blocks will ask for and keep the answers, beside the `frame`'s.
pub(crate) async fn load_blocks(
    loader: &Loader<'_>,
    page: &SitePage,
    site: SiteId,
    settings: &SiteSettings,
    request_query: &[(String, String)],
    frame: &LoadedResources,
) -> Result<LoadedResources, DbError> {
    load_blocks_from(
        loader,
        page,
        site,
        settings,
        request_query,
        frame,
        &AttachmentSource::Stored,
    )
    .await
}

/// The stored-page snapshot, with the attachments a preview body carries
/// instead of the `site_block_attachment` rows of a stored page.
pub(crate) async fn load_preview_blocks(
    loader: &Loader<'_>,
    page: &SitePage,
    site: SiteId,
    settings: &SiteSettings,
    request_query: &[(String, String)],
    attachments: &[(BlockId, Vec<ResolvedAttachment>)],
    frame: &LoadedResources,
) -> Result<LoadedResources, DbError> {
    load_blocks_from(
        loader,
        page,
        site,
        settings,
        request_query,
        frame,
        &AttachmentSource::Preview(attachments),
    )
    .await
}

/// One attachment to resolve, from either source.
struct Pending {
    item: Option<db::ItemId>,
    media: Option<db::MediaId>,
    caption: String,
}

/// Where a block's attachments come from.
enum AttachmentSource<'a> {
    /// The page's stored `site_block_attachment` rows.
    Stored,
    /// The request body of a preview, keyed by the render block id.
    Preview(&'a [(BlockId, Vec<ResolvedAttachment>)]),
}

impl AttachmentSource<'_> {
    /// The attachments of one block, in input order.
    async fn for_block(
        &self,
        loader: &Loader<'_>,
        block: BlockId,
    ) -> Result<Vec<Pending>, DbError> {
        match self {
            Self::Stored => Ok(
                with_db!(loader.pool(), |db| SiteBlockAttachmentRepo::new(db)
                    .list_for_block(loader.db_block_id(block))
                    .await)?
                .into_iter()
                .map(|row| Pending {
                    item: row.item_id,
                    media: row.media_id,
                    caption: row.caption,
                })
                .collect(),
            ),
            Self::Preview(blocks) => Ok(blocks
                .iter()
                .find(|(id, _)| *id == block)
                .map(|(_, attachments)| {
                    attachments
                        .iter()
                        .map(|attachment| Pending {
                            item: attachment.item,
                            media: attachment.media,
                            caption: attachment.caption.clone(),
                        })
                        .collect()
                })
                .unwrap_or_default()),
        }
    }
}

async fn load_blocks_from(
    loader: &Loader<'_>,
    page: &SitePage,
    site: SiteId,
    settings: &SiteSettings,
    request_query: &[(String, String)],
    frame: &LoadedResources,
    source: &AttachmentSource<'_>,
) -> Result<LoadedResources, DbError> {
    let mut loaded = LoadedResources {
        assets: frame.assets.clone(),
        ..LoadedResources::default()
    };
    for block in &page.blocks {
        match &block.data {
            BlockData::BrowsePreview(data) => {
                let (kind, search) = browse_preview::search(data, site, settings);
                let result = loader.search(kind, &search).await?;
                // An empty preview asks whether the site holds any item at all.
                if kind == ResourceKind::Item && result.resources.is_empty() {
                    let probe = browse_preview::site_items_probe(site);
                    let held = loader.search(ResourceKind::Item, &probe).await?;
                    loaded.searches.push((ResourceKind::Item, probe, held));
                }
                loaded.searches.push((kind, search, result));
            }
            BlockData::ListOfSites(data) => {
                let search = list_of_sites_search(data, site, request_query);
                let result = loader.search_sites(&search).await?;
                loaded.sites.push((search, result));
            }
            BlockData::Media(data) => {
                let options = media_options(
                    data.thumbnail_type.as_deref(),
                    Some(settings.attachment_link_type()),
                );
                let pending = source.for_block(loader, block.id).await?;
                load_attachments(loader, block.id, &options, false, &mut loaded, pending).await?;
            }
            BlockData::ItemWithMetadata => {
                let options = media_options(None, None);
                let pending = source.for_block(loader, block.id).await?;
                load_attachments(loader, block.id, &options, true, &mut loaded, pending).await?;
            }
            BlockData::Asset(attachments) => {
                for attachment in attachments {
                    if let Some(id) = attachment.id {
                        load_asset(loader, id, &mut loaded).await?;
                    }
                }
            }
            BlockData::ListOfPages {
                pagelist: Some(pagelist),
            } if list_of_pages::shows_cards(block) => {
                let ids: Vec<PageId> = list_of_pages::page_ids(pagelist)
                    .into_iter()
                    .filter(|id| !loaded.page_cards.iter().any(|(stored, _)| stored == id))
                    .collect();
                let cards = loader.page_cards(&ids).await?;
                loaded.page_cards.extend(cards);
            }
            _ => {}
        }
        // `AbstractLayout::getBlockInlineStyles` searches the background asset
        // for every block whose `layout_data` names one.
        if let Some(id) = block.layout_data.background_image_asset {
            load_asset(loader, id, &mut loaded).await?;
        }
        // A Romeka block's settings name their own assets (the hero's
        // background), and its rich render reads them through `read_asset`.
        if let Some(carrier) = &block.layout_data.romeka {
            for id in omeka_site::blocks::romeka::asset_refs(carrier) {
                load_asset(loader, id, &mut loaded).await?;
            }
            let layout = block.layout.wire_name().unwrap_or_default();
            let media = omeka_site::blocks::romeka::media_refs(layout, carrier);
            let items = match omeka_site::blocks::romeka::items(carrier) {
                Some(selection) => load_selection(loader, site, selection, &mut loaded).await?,
                None => BlockItems::default(),
            };
            load_images(loader, &media, &items, &mut loaded).await?;
        }
    }
    Ok(loaded)
}

/// The items a Romeka block selects: each picked item the caller may see, or
/// the answer to its search, keyed as the block's render asks. A picked item's
/// main media carries its large thumbnail, the size a gallery or a card shows. Answers the picked
/// items.
async fn load_selection(
    loader: &Loader<'_>,
    site: SiteId,
    selection: ItemSelection,
    loaded: &mut LoadedResources,
) -> Result<BlockItems, DbError> {
    match selection {
        ItemSelection::Picked(ids) => {
            let ids: Vec<db::ItemId> = ids.iter().map(|id| db::ItemId(id.get())).collect();
            let items = loader.read_block_items(&ids, &[], false).await?;
            let options = media_options(Some("large"), None);
            for id in ids {
                if let Some(view) = loader.block_item(&items, id, &options).await? {
                    keep_item(loaded, id, view);
                }
            }
            Ok(items)
        }
        ItemSelection::Query(query) => {
            let search = ItemSelection::browse_query(&query, site, ItemSelection::LIMIT);
            let result = loader.search(ResourceKind::Item, &search).await?;
            loaded.searches.push((ResourceKind::Item, search, result));
            Ok(BlockItems::default())
        }
    }
}

/// Keep one asset in the snapshot unless it is already there.
async fn load_asset(
    loader: &Loader<'_>,
    id: AssetId,
    loaded: &mut LoadedResources,
) -> Result<(), DbError> {
    if loaded.assets.iter().any(|(stored, _)| *stored == id) {
        return Ok(());
    }
    let row: Option<AssetRow> = with_db!(loader.pool(), |dbp| AssetRepo::new(dbp)
        .get(db::AssetId::from(id.get()))
        .await)?;
    if let Some(row) = row {
        let kind = AssetKind::of_media_type(&row.media_type);
        // Only the asset block's file link prints a size, and it prints it for
        // a file that is not a picture. A picture therefore costs no store
        // read. The read is blocking (a `HeadObject` on an object store), so it
        // runs off the async workers, as the IIIF extent reads do.
        let size = if kind.is_image() {
            None
        } else {
            let files = loader.files().clone();
            let path = asset_storage_path(&row);
            tokio::task::spawn_blocking(move || files.size(&path))
                .await
                .ok()
                .flatten()
        };
        loaded
            .assets
            .push((id, asset_view(loader.files(), &row, size)));
    }
    Ok(())
}

fn asset_view(files: &FileUrls, row: &AssetRow, size: Option<u64>) -> AssetView {
    let thumbnail = thumbnail_for_asset(files, row);
    AssetView {
        id: AssetId::new(row.id.0),
        title: row.name.clone(),
        url: Some(thumbnail.url.clone()),
        thumbnail: Some(thumbnail),
        kind: AssetKind::of_media_type(&row.media_type),
        size,
    }
}

/// Keep the image of each media a Romeka setting names, when the visitor may
/// see the media and its item, as `ResourceVisibilityFilter` decides for an
/// attachment. `items` are the items the same block picks.
async fn load_images(
    loader: &Loader<'_>,
    ids: &[MediaId],
    items: &BlockItems,
    loaded: &mut LoadedResources,
) -> Result<(), DbError> {
    let ids: Vec<db::MediaId> = ids
        .iter()
        .filter(|id| !loaded.images.iter().any(|(stored, _)| stored == *id))
        .map(|id| db::MediaId(id.get()))
        .collect();
    let seen = with_db!(loader.pool(), |dbp| RelationRepo::new(dbp)
        .media(&ids, loader.visibility())
        .await)?;
    for media in &seen {
        let Some(path) = media_image_path(media) else {
            continue;
        };
        let url = if let Some(filename) = path.strip_prefix("original/") {
            let download = Download::of(
                media.media_type.as_deref(),
                media.source.as_deref(),
                filename,
            );
            loader.files().original(&path, &download)
        } else {
            let item_is_public = loader.block_item_is_public(items, media.item_id).await?;
            let kind = FileKind::Thumbnail {
                public: media.resource.is_public && item_is_public,
            };
            loader.files().url(&path, kind)
        };
        loaded.images.push((
            MediaId::new(media.id().0),
            Thumbnail::new(url, loader.alt_text(media).await?.unwrap_or_default()),
        ));
    }
    Ok(())
}

/// Load one block's attachments: the item views and media refs they resolve to,
/// and the attachment list the block reads. `lists` says that the block prints
/// the item sets and the files of each item.
async fn load_attachments(
    loader: &Loader<'_>,
    block: BlockId,
    options: &omeka_media::render::RenderOptions,
    lists: bool,
    loaded: &mut LoadedResources,
    pendings: Vec<Pending>,
) -> Result<(), DbError> {
    let items: Vec<db::ItemId> = pendings.iter().filter_map(|pending| pending.item).collect();
    let media: Vec<db::MediaId> = pendings
        .iter()
        .filter_map(|pending| pending.media)
        .collect();
    let items = loader.read_block_items(&items, &media, lists).await?;
    let mut refs = Vec::with_capacity(pendings.len());
    for pending in &pendings {
        // `ResourceVisibilityFilter` drops a `SiteBlockAttachment` whose item or
        // media the caller cannot see, so the whole attachment is skipped.
        let item_id = pending.item;
        let media_id = pending.media;
        let media_row = match media_id {
            Some(id) => match items.media.get(&id) {
                Some(media) => Some(media),
                None => continue,
            },
            None => None,
        };
        let mut item_url = String::new();
        if let Some(id) = item_id {
            let Some(view) = loader.block_item(&items, id, options).await? else {
                continue;
            };
            item_url.clone_from(&view.url);
            // Another block of the page can have kept the item without its lists.
            let kept = keep_item(loaded, id, view);
            loader.show_block_lists(&items, id, kept);
        }
        if let Some(media_row) = media_row {
            let item_is_public = loader
                .block_item_is_public(&items, media_row.item_id)
                .await?;
            let media_ref = loader
                .media_ref(media_row, &item_url, item_is_public, options)
                .await?;
            let id = media_row.id();
            if !loaded
                .media
                .iter()
                .any(|(stored, _)| *stored == MediaId::new(id.0))
            {
                loaded.media.push((MediaId::new(id.0), media_ref));
            }
        }
        refs.push(AttachmentRef {
            item: item_id.map(|id| omeka_core::ids::ItemId::new(id.0)),
            media: media_id.map(|id| MediaId::new(id.0)),
            caption: pending.caption.clone(),
        });
    }
    loaded.attachments.push((block, refs));
    Ok(())
}

/// Keep one item view in the snapshot unless the item is already there, and
/// answer the one kept.
fn keep_item(
    loaded: &mut LoadedResources,
    id: db::ItemId,
    view: ResourceView,
) -> &mut ResourceView {
    let kept = loaded
        .resources
        .iter()
        .position(|(kind, stored, _)| *kind == ResourceKind::Item && *stored == id.0);
    let index = kept.unwrap_or_else(|| {
        loaded.resources.push((ResourceKind::Item, id.0, view));
        loaded.resources.len() - 1
    });
    &mut loaded.resources[index].2
}

/// The `SiteQuery` `crates/omeka-site/src/blocks/list_of_sites.rs::render_block`
/// builds, mirrored for the same equality lookup.
fn list_of_sites_search(
    data: &ListOfSitesData,
    site: SiteId,
    request_query: &[(String, String)],
) -> SiteQuery {
    let sort = match data.sort.as_deref() {
        Some("oldest") => SiteSort::Oldest,
        Some("newest") => SiteSort::Newest,
        _ => SiteSort::Alpha,
    };
    let limit = data
        .limit
        .and_then(|limit| usize::try_from(limit).ok())
        .filter(|limit| *limit > 0);
    let paginate = limit.is_some() && data.pagination.unwrap_or(false);
    let page = if paginate {
        query_page(request_query).max(1)
    } else {
        1
    };
    SiteQuery {
        sort,
        limit,
        exclude: data.exclude_current.unwrap_or(true).then_some(site),
        page: paginate.then_some(page),
    }
}

fn query_page(query: &[(String, String)]) -> usize {
    query
        .iter()
        .find(|(key, _)| key == "page")
        .and_then(|(_, value)| value.parse().ok())
        .unwrap_or(1)
}
