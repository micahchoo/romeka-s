//! The Image API routes over a stored media file, and the canvas a media
//! becomes in a manifest.
//!
//! The pixel work is [`omeka_media::iiif_image`]; this module reads the media
//! as a visitor may see it, finds its file, and keeps the tiles `info.json`
//! offers in the store under `iiif/v2/<storage id>/<tile path>`. A second request
//! for the same tile is a read of those bytes, with no decode. Every other answer
//! is made anew, a small one of the whole picture from its large derivative.
//! [`super::decodes`] shares and bounds the decodes these requests need. A media's
//! tiles go with it ([`drop_tiles`]).

use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::Response;
use omeka_api::write::files::drop_tiles;
use omeka_db::ids::MediaId;
use omeka_db::repos::BulkRepo;
use omeka_db::{DbPool, with_db};
use omeka_media::access::{AccessTarget, copy_path};
use omeka_media::iiif_image::{self, Header, ImageFormat, ImageRequest, Plan, tiles_folder};
use omeka_media::kind::{KindInput, MediaKind};
use omeka_media::store::Store;
use serde_json::Value;
use tokio::runtime::Handle;

use super::manifest::{CanvasMedia, LocalImage, Original, Painting};
use crate::AppState;

/// The media type of an Image API 3 `info.json`.
const INFO_TYPE: &str = "application/ld+json;profile=\"http://iiif.io/api/image/3/context.json\"";

/// The ready access copy a media representation reports: the URL to play and
/// its type. `None` when the original is what a browser plays, the copy is
/// still being made, or the type has no copy.
fn access_copy(media: &Value) -> Option<(String, String)> {
    let access = media.get("o-module-romeka:access")?;
    if access.get("state").and_then(Value::as_str) != Some("ready") {
        return None;
    }
    Some((
        access.get("url").and_then(Value::as_str)?.to_string(),
        access
            .get("media_type")
            .and_then(Value::as_str)?
            .to_string(),
    ))
}

/// The kind of one media representation, through the crate's one kind table.
fn kind_of(media: &Value) -> MediaKind {
    let text = |key: &str| media.get(key).and_then(Value::as_str).unwrap_or("");
    MediaKind::of(&KindInput {
        renderer: text("o:renderer"),
        ingester: text("o:ingester"),
        media_type: media.get("o:media_type").and_then(Value::as_str),
        extension: media
            .get("o:filename")
            .and_then(Value::as_str)
            .and_then(|filename| filename.rsplit_once('.'))
            .map(|(_, extension)| extension),
        has_thumbnails: media
            .get("o:thumbnail_urls")
            .and_then(|urls| urls.get("large"))
            .and_then(Value::as_str)
            .is_some(),
    })
}

/// The stored file behind a media representation: the names a canvas, an
/// extent read and the Image API all build paths from.
struct StoredFile {
    /// The filename's stem, which every derivative is named after.
    storage_id: String,
    /// The filename's extension, which `ffprobe` reads to pick a demuxer.
    extension: Option<String>,
    original_path: String,
    original_url: Option<String>,
    media_type: Option<String>,
    large_url: Option<String>,
}

impl StoredFile {
    /// The file a media representation stores, `None` for a media with no
    /// stored original.
    fn of(media: &Value) -> Option<Self> {
        let text = |key: &str| media.get(key).and_then(Value::as_str);
        let filename = text("o:filename")?;
        let (storage_id, extension) = match filename.rsplit_once('.') {
            Some((stem, extension)) => (stem.to_string(), Some(extension.to_string())),
            None => (filename.to_string(), None),
        };
        let url = |kind: &str| {
            media
                .get("o:thumbnail_urls")
                .and_then(|urls| urls.get(kind))
                .and_then(Value::as_str)
                .map(str::to_string)
        };
        Some(Self {
            storage_id,
            extension,
            original_path: format!("original/{filename}"),
            original_url: text("o:original_url").map(str::to_string),
            media_type: text("o:media_type").map(str::to_string),
            large_url: url("large"),
        })
    }
}

/// A stored image this server can serve through the Image API, read from a
/// media representation.
struct StoredImage {
    storage_id: String,
    extension: Option<String>,
    /// The file the Image API decodes: the JPEG access master when one exists,
    /// else the original, or for a file whose original no decoder here reads (a
    /// camera RAW, an AVIF, a HEIC), the derivative that stands in for it.
    display_path: String,
    original_url: String,
    media_type: String,
    large_url: String,
    square_url: Option<String>,
    is_public: bool,
}

impl StoredImage {
    /// The image a media representation stores, `None` for a media that is
    /// not a local image with derivatives.
    fn of(media: &Value, kind: MediaKind, store: &dyn Store) -> Option<Self> {
        if kind != MediaKind::LocalImage {
            return None;
        }
        let file = StoredFile::of(media)?;
        let square_url = media
            .get("o:thumbnail_urls")
            .and_then(|urls| urls.get("square"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let media_type = file.media_type?;
        let display_path = omeka_media::access::display_path(
            store,
            &file.storage_id,
            file.extension.as_deref(),
            Some(&media_type),
        );
        Some(Self {
            storage_id: file.storage_id,
            extension: file.extension,
            display_path,
            original_url: file.original_url?,
            media_type,
            large_url: file.large_url?,
            square_url,
            is_public: media.get("o:is_public").and_then(Value::as_bool) == Some(true),
        })
    }

    /// Whether the media row is gone, or the display file is another one than
    /// when this image was read. A row that cannot be read counts as there.
    fn is_outdated(&self, store: &dyn Store, pool: &DbPool) -> bool {
        let row = Handle::current().block_on(async {
            with_db!(pool, |db| BulkRepo::new(db)
                .storage_in_use(&self.storage_id)
                .await)
        });
        matches!(row, Ok(false))
            || self.display_path
                != omeka_media::access::display_path(
                    store,
                    &self.storage_id,
                    self.extension.as_deref(),
                    Some(&self.media_type),
                )
    }

    /// Whether the Image API decodes the JPEG access master.
    fn has_master(&self) -> bool {
        self.display_path == copy_path(&self.storage_id, AccessTarget::Jpeg)
    }

    fn large_path(&self) -> String {
        format!("large/{}.jpg", self.storage_id)
    }
}

/// The canvas a media representation becomes, `None` for a media no canvas
/// can paint.
///
/// A time-based canvas needs a duration, so an audio or video media whose
/// extent is unknown gets none; its notes still work through the annotation
/// service.
pub(super) async fn canvas_media(state: &AppState, media: &Value) -> Option<CanvasMedia> {
    let id = media.get("o:id").and_then(Value::as_u64)?;
    let label = ["o:title", "o:source"]
        .into_iter()
        .find_map(|key| {
            media
                .get(key)
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
        })
        .unwrap_or("[Untitled]")
        .to_string();
    let kind = kind_of(media);
    let painting = match kind {
        MediaKind::LocalImage => {
            let extents = &state.extents;
            // The store is asked for a master.
            let row = media.clone();
            let image = extents
                .with_store(move |store| StoredImage::of(&row, kind, store))
                .await??;
            let size = extents.image(&image.display_path).await?;
            let large_size = extents.image(&image.large_path()).await?;
            Painting::Local(LocalImage {
                original_url: image.original_url,
                media_type: image.media_type,
                size,
                large_url: image.large_url,
                large_size,
                square_url: image.square_url,
                service: service_id(state, id),
            })
        }
        MediaKind::IiifImage => Painting::Remote(media.get("data")?.clone()),
        MediaKind::Pdf { first_page: true } => first_page(state, media).await?,
        MediaKind::Document => {
            // An office document paints its PDF copy's first page; before the
            // copy is ready there is no page and the media has no canvas.
            access_copy(media)?;
            first_page(state, media).await?
        }
        MediaKind::Audio | MediaKind::Video => {
            let file = StoredFile::of(media)?;
            let extent = state
                .extents
                .av(MediaId(id), &file.original_path, file.extension.as_deref())
                .await;
            let duration_s = extent.duration_ms? as f64 / 1000.0;
            let original = Original {
                url: file.original_url?,
                media_type: file.media_type?,
            };
            // A ready access copy is what a viewer plays; the original stays
            // linked through `rendering`. The duration is the probe's, which the
            // copy keeps, so a time-based note still names a moment inside it.
            let (url, media_type, original) = match access_copy(media) {
                Some((url, media_type)) => (url, media_type, Some(original)),
                None => (original.url.clone(), original.media_type.clone(), None),
            };
            match kind {
                MediaKind::Audio => Painting::Sound {
                    url,
                    media_type,
                    duration_s,
                    original,
                },
                _ => Painting::Video {
                    url,
                    media_type,
                    duration_s,
                    size: extent.size,
                    poster: file.large_url,
                    original,
                },
            }
        }
        _ => return None,
    };
    Some(CanvasMedia {
        id,
        label,
        painting,
        annotation_page: None,
    })
}

fn service_id(state: &AppState, media: u64) -> String {
    format!("{}/iiif/image/3/{media}", state.base.as_str())
}

/// The still canvas a PDF, or an office document's PDF copy, paints: its first
/// page's large derivative, with the document it was read from as the
/// `rendering`. `None` when the page derivative is not stored, so a media whose
/// copy failed has no canvas rather than a broken one.
async fn first_page(state: &AppState, media: &Value) -> Option<Painting> {
    let file = StoredFile::of(media)?;
    let page = format!("large/{}.jpg", file.storage_id);
    let size = state.extents.image(&page).await?;
    Some(Painting::Still {
        url: file.large_url?,
        size,
        original: Original {
            url: file.original_url?,
            media_type: file.media_type?,
        },
    })
}

/// The stored image behind a media id and its header, as the request's caller
/// may see it.
async fn visible_image(
    state: &AppState,
    headers: &HeaderMap,
    media: u64,
) -> Option<(StoredImage, Header)> {
    let api = super::visitor_api(state, headers).await?;
    let media = super::read(&api, "media", media).await?;
    let image = StoredImage::of(&media, kind_of(&media), state.store.as_ref())?;
    let header = state.extents.header(&image.display_path).await?;
    Some((image, header))
}

/// `GET /iiif/image/3/<media>/info.json`.
pub(super) async fn info(
    State(state): State<AppState>,
    Path(media): Path<u64>,
    headers: HeaderMap,
) -> Response {
    let Some((image, header)) = visible_image(&state, &headers, media).await else {
        return super::not_found();
    };
    let (width, height) = header.size;
    let info = iiif_image::info(&service_id(&state, media), width, height);
    answer(INFO_TYPE, image.is_public, Body::from(info.to_string()))
}

/// `GET /iiif/image/3/<media>/<region>/<size>/<rotation>/<quality>.<format>`.
pub(super) async fn image(
    State(state): State<AppState>,
    Path((media, region, size, rotation, file)): Path<(u64, String, String, String, String)>,
    headers: HeaderMap,
) -> Response {
    let request = match ImageRequest::parse(&region, &size, &rotation, &file) {
        Ok(request) => request,
        Err(error) => return bad_request(&error.to_string()),
    };
    let Some((image, header)) = visible_image(&state, &headers, media).await else {
        return super::not_found();
    };
    let (width, height) = header.size;
    let plan = match request.plan(width, height) {
        Ok(plan) => plan,
        Err(error) => return bad_request(&error.to_string()),
    };
    let format = request.format;
    let image = Arc::new(image);
    // Only the tiles `info.json` offers are stored, each in the one form it has
    // there.
    let cached = plan
        .offered_tile(width, height)
        .filter(|_| format == ImageFormat::Jpg)
        .map(|tile| format!("{}/{tile}/0/default.jpg", tiles_folder(&image.storage_id)));
    let kept = match &cached {
        Some(cached) => kept_answer(&state.store, cached).await,
        None => None,
    };
    let bytes = match kept {
        Some(bytes) => Some(bytes),
        None => rendered(&state, &image, header, plan, format, cached).await,
    };
    match bytes {
        Some(bytes) => answer(format.media_type(), image.is_public, Body::from(bytes)),
        None => crate::empty_internal_error(),
    }
}

/// The answer to `plan` made now, and stored at `cached` when it has a place.
async fn rendered(
    state: &AppState,
    image: &Arc<StoredImage>,
    header: Header,
    plan: Plan,
    format: ImageFormat,
    cached: Option<String>,
) -> Option<Vec<u8>> {
    let keep = || {
        let (store, pool) = (Arc::clone(&state.store), state.pool.clone());
        let (image, cached) = (Arc::clone(image), cached.clone());
        move |bytes: &[u8]| {
            if let Some(cached) = cached {
                keep_answer(store.as_ref(), &pool, &image, &cached, bytes, format);
            }
        }
    };
    // The large derivative shows what the picture shows, except that it is white
    // where a picture is transparent. An answer that is not scaled keeps the
    // picture's own pixels. The worker makes the derivative again after it stored
    // the master, so a tile that stays is cut from the master itself.
    if !header.alpha
        && (cached.is_none() || !image.has_master())
        && plan.is_whole(header.size.0, header.size.1)
        && (plan.width, plan.height) != header.size
    {
        let path = image.large_path();
        if let Some(large) = state.extents.header(&path).await
            && plan.width <= large.size.0
            && plan.height <= large.size.1
        {
            // The whole of the file as it is now: the remembered size can be
            // that of an earlier derivative.
            let plan = Plan {
                crop_width: u32::MAX,
                crop_height: u32::MAX,
                ..plan
            };
            let bytes = state
                .decodes
                .render(&path, large.decode_bytes, plan, format, keep())
                .await;
            // One that does not decode leaves the answer to the picture.
            if bytes.is_some() {
                return bytes;
            }
        }
    }
    state
        .decodes
        .render(
            &image.display_path,
            header.decode_bytes,
            plan,
            format,
            keep(),
        )
        .await
}

/// The answer stored at `cached`, `None` when it has to be rendered.
async fn kept_answer(store: &Arc<dyn Store>, cached: &str) -> Option<Vec<u8>> {
    let store = Arc::clone(store);
    let cached = cached.to_string();
    tokio::task::spawn_blocking(move || {
        store
            .exists(&cached)
            .ok()?
            .then(|| store.read(&cached))?
            .ok()
    })
    .await
    .ok()?
}

/// Store an answer at `cached`. After a failed write the next request renders
/// again.
///
/// The tiles are dropped after the row is gone, or after the full-size copy is
/// stored. This asks for both once the answer is stored, so whichever is last
/// drops it. It asks here, on the blocking pool, because a browser that gives up
/// on a tile ends the request and not this.
fn keep_answer(
    store: &dyn Store,
    pool: &DbPool,
    image: &StoredImage,
    cached: &str,
    bytes: &[u8],
    format: ImageFormat,
) {
    if let Err(error) = store.put(bytes, cached, Some(format.media_type())) {
        tracing::warn!(%error, cached, "the IIIF image cache could not keep an answer");
    }
    if image.is_outdated(store, pool) {
        drop_tiles(store, &image.storage_id);
    }
}

/// An Image API answer. A public media's answer may sit in any cache for a
/// day; a private one stays in the browser.
fn answer(media_type: &str, is_public: bool, body: Body) -> Response {
    let cache = if is_public {
        "public, max-age=86400"
    } else {
        "private, max-age=86400"
    };
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, media_type)
        .header(header::CACHE_CONTROL, cache)
        .header(
            header::ACCESS_CONTROL_ALLOW_ORIGIN,
            HeaderValue::from_static("*"),
        )
        .body(body)
        .unwrap_or_else(|_| crate::empty_internal_error())
}

fn bad_request(message: &str) -> Response {
    Response::builder()
        .status(StatusCode::BAD_REQUEST)
        .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .header(
            header::ACCESS_CONTROL_ALLOW_ORIGIN,
            HeaderValue::from_static("*"),
        )
        .body(Body::from(message.to_string()))
        .unwrap_or_else(|_| crate::empty_internal_error())
}
