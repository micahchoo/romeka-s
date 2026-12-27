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

use omeka_core::site::RomkaCarrier;
use omeka_db::ids::SiteId;
use omeka_db::rows::{MediaRow, SiteBlockRow};
use omeka_site::blocks::BlockLayout;
use omeka_site::blocks::iiif_image::{IiifImage, media_info_path};
use omeka_site::blocks::romeka;
use serde_json::{Value, json};

use super::block_source::BlockSource;
use crate::errors::ApiError;
use crate::read::Api;

/// One block on its way to storage or to a reader of its page.
pub struct CarriedBlock<'b> {
    /// `None` for the welcome page of a site not yet stored: no block can name a page of that site.
    pub site: Option<SiteId>,
    pub layout: &'b str,
    pub data: &'b mut Value,
    pub layout_data: &'b mut Option<Value>,
}

impl CarriedBlock<'_> {
    fn carrier(&self) -> Option<RomkaCarrier> {
        carrier(self.layout_data.as_ref())
    }

    fn html(&self) -> &str {
        self.data.get("html").and_then(Value::as_str).unwrap_or("")
    }
}

/// The Romeka carrier rule for blocks on their way to storage.
///
/// An `html` block whose `o:layout_data.romeka` names a registered Romeka block
/// has `o:data.html` regenerated from that block's plain renderer, `plain_hash`
/// set to the hash of what was stored and `v` set to
/// [`romeka::CARRIER_VERSION`], which migrates a version 1 hash on its first
/// save. A stored hash that does not vouch for `o:data.html` is an edit made
/// outside this product: the write keeps that edit and leaves the hash alone.
///
/// The preview route reuses this function, so a preview renders the same plain
/// rendering a save would store. What the blocks name is read together, so more
/// blocks need no more statements ([`BlockSource`]).
///
/// # Errors
/// [`ApiError`] when a record cannot be read or a block's query is refused.
pub async fn carry_blocks(api: &Api<'_>, blocks: &mut [CarriedBlock<'_>]) -> Result<(), ApiError> {
    let made = carriers(blocks, romeka::needs_plain);
    let source = BlockSource::load(api, wanted(blocks, &made)).await?;
    if let Some(error) = source.refused {
        return Err(error);
    }
    make_all(api, &source, blocks, &made);
    Ok(())
}

/// The blocks as a save would store them at this moment, for a read of their pages.
///
/// The plain rendering and the image address name records as they are now. Every other block is
/// answered as stored, an edit made outside this product included.
///
/// A stored page is always answered. A block shows nothing of a record that is gone, of a query
/// that is refused or of a source that cannot be read, and is empty when no registered block makes
/// it.
pub(crate) async fn blocks_now(api: &Api<'_>, blocks: &mut [CarriedBlock<'_>]) {
    let made = carriers(blocks, romeka::stored_matches);
    let source = BlockSource::load(api, wanted(blocks, &made))
        .await
        .unwrap_or_default();
    make_all(api, &source, blocks, &made);
}

/// Whether the `html` of a stored block is what [`carry_blocks`] made of its settings. The search
/// index takes the words of such a block from its settings alone: a record that the block shows is
/// found by its own row.
#[must_use]
pub fn html_is_made(block: &SiteBlockRow) -> bool {
    let html = block.data.get("html").and_then(Value::as_str);
    block.layout == "html"
        && carrier(block.layout_data.as_ref())
            .is_some_and(|carrier| romeka::stored_matches(&carrier, html.unwrap_or("")))
}

fn carrier(layout_data: Option<&Value>) -> Option<RomkaCarrier> {
    layout_data?.get("romeka").and_then(RomkaCarrier::parse)
}

/// The carrier of each block that is made from it: an `html` block that `is_made` accepts, and an
/// IIIF image of a site media.
fn carriers(
    blocks: &[CarriedBlock<'_>],
    is_made: fn(&RomkaCarrier, &str) -> bool,
) -> Vec<Option<RomkaCarrier>> {
    let made = |block: &CarriedBlock<'_>, carrier: &RomkaCarrier| {
        if block.layout == IiifImage.name() {
            !romeka::media_refs(block.layout, carrier).is_empty()
        } else {
            block.layout == "html" && is_made(carrier, block.html())
        }
    };
    blocks
        .iter()
        .map(|block| block.carrier().filter(|carrier| made(block, carrier)))
        .collect()
}

fn wanted<'b>(
    blocks: &'b [CarriedBlock<'_>],
    made: &'b [Option<RomkaCarrier>],
) -> impl Iterator<Item = (Option<SiteId>, &'b str, &'b RomkaCarrier)> {
    blocks
        .iter()
        .zip(made)
        .filter_map(|(block, carrier)| Some((block.site, block.layout, carrier.as_ref()?)))
}

fn make_all(
    api: &Api<'_>,
    source: &BlockSource,
    blocks: &mut [CarriedBlock<'_>],
    made: &[Option<RomkaCarrier>],
) {
    for (block, carrier) in blocks.iter_mut().zip(made) {
        let Some(carrier) = carrier else {
            continue;
        };
        if block.layout == IiifImage.name() {
            let address = image_url(api, source, carrier);
            set_text(block.data, "image_url", address);
        } else {
            make_html(api, source, block, carrier);
        }
    }
}

fn make_html(
    api: &Api<'_>,
    source: &BlockSource,
    block: &mut CarriedBlock<'_>,
    carrier: &RomkaCarrier,
) {
    let plain = romeka::plain_for(carrier, &source.refs(api, block.site, carrier));
    if let Some(Value::Object(stored)) = block
        .layout_data
        .as_mut()
        .and_then(|data| data.get_mut("romeka"))
    {
        let hash = romeka::plain_hash(plain.as_deref().unwrap_or(""));
        stored.insert("plain_hash".to_string(), Value::String(hash));
        // The settings of a block this version does not know keep the version that wrote them.
        if plain.is_some() {
            stored.insert("v".to_string(), Value::from(romeka::CARRIER_VERSION));
        }
    }
    set_text(block.data, "html", plain.unwrap_or_default());
}

/// The Image API address on this server of the site media an IIIF image chose.
///
/// A chosen media no visitor may see gives the empty address, on which upstream
/// renders nothing.
fn image_url(api: &Api<'_>, source: &BlockSource, carrier: &RomkaCarrier) -> String {
    romeka::media_refs(IiifImage.name(), carrier)
        .into_iter()
        .find(|id| source.shows_media(*id))
        .map_or_else(String::new, |id| {
            format!("{}{}", api.base().as_str(), media_info_path(id))
        })
}

/// Set one text member of a block's data, which becomes an object when it is none.
fn set_text(data: &mut Value, member: &str, text: String) {
    match data {
        Value::Object(members) => {
            members.insert(member.to_string(), Value::String(text));
        }
        _ => *data = json!({ member: text }),
    }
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
