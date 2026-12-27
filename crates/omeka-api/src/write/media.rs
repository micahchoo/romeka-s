//! `POST` and `PUT` for `media`.
//!
//! `MediaAdapter` sets the ingester and renderer only on create, links the item
//! (and refuses the row when none is given), stores the ingester's `data`, and
//! takes the owner from the item. `position`, `o:lang` and `o:alt_text` hydrate
//! on every write.
//!
//! A create runs the ingester itself, through `omeka-media`'s registry, so the
//! media row carries what the ingester produced: the stored file and its facts
//! (`upload`, `url`, `youtube`, `iiif`), the typed payload (`oembed`, `youtube`,
//! `iiif`, `iiif_presentation`) and the purified body (`html`). The ingester
//! reads the request content the way `Request::getContent()` does, so
//! `Ingester\Url`'s `ingest_url` and `Ingester\Html`'s `html` are top-level
//! members of the body, not of `data`. `data` stays the member
//! `MediaAdapter::hydrate` copies when the ingester writes no payload of its own.
//!
//! `Ingester\Fallback` backs every unregistered name and has no renderer, so an
//! unknown ingester is refused the way upstream refuses the fallback.
//!
//! A create outside an import does not make the file's derivatives: it stores
//! the original, queues the row (`crate::derivatives`) and answers at once with
//! `o-module-romeka:preview` pending. Only the ingesters that store a readable
//! original defer; the ones that fetch a thumbnail of something they do not
//! store keep making it in the request, because no job could re-read it.

use std::sync::Arc;

use chrono::NaiveDateTime;
use omeka_core::ids::{ItemId as CoreItemId, MediaId as CoreMediaId};
use omeka_core::permissions::SubjectKind;
use omeka_core::resource::{Media as CoreMedia, Timestamp};
use omeka_db::ids::{ItemId, MediaId, ResourceId, UserId};
use omeka_db::repos::{Deletion, ImportTouchRepo, ItemRepo, MediaRepo, Seen, UserUploadRepo};
use omeka_db::rows::{AsRead, ImportTarget, ItemRow, MediaRow, NewMedia};
use omeka_db::with_db;
use omeka_media::data::MediaData;
use omeka_media::http_client::HttpClient;
use omeka_media::ingest::{
    ErrorStore, HtmlPurifier, IngestEnv, IngestRequest, IngesterRegistry, MediaDraft, UploadedFiles,
};
use omeka_media::oembed::{Oembed, OembedAllowList};
use omeka_media::store::{Store, Thumbnailer};
use omeka_media::thumbnailer::ImageThumbnailer;
use omeka_media::validation::FileValidation;
use serde_json::Value;

use crate::errors::{ApiError, ValidationErrors};
use crate::messages;
use crate::read::query::media_visibility;
use crate::read::{Api, ApiResponse, db_error, not_found, parse_id};
use crate::write::access;
use crate::write::body::{Payload, php_json, ref_row};
use crate::write::fulltext;
use crate::write::resource::{self, not_found as ref_not_found};
use crate::write::values;

const MEDIA_CLASS: &str = "Omeka\\Entity\\Media";
const OWNED: resource::Owned = resource::Owned::new(SubjectKind::Media);
const ITEM_CLASS: &str = "Omeka\\Entity\\Item";

const CONTROL: &[&str] = &[
    "o:is_public",
    "o:owner",
    "o:resource_class",
    "o:resource_template",
    "o:thumbnail",
    "o:ingester",
    "o:renderer",
    "o:item",
    "o:source",
    "o:lang",
    "o:alt_text",
    "data",
    "position",
    // The parameters the `Media\Ingester\*` classes read out of the request
    // content. They name no property, so they are control like `data` is.
    "html",
    "ingest_url",
    "store_original",
    "file_index",
    "refresh_oembed",
    "start",
    "end",
    // The staged upload a create ingests instead of a request body (G1).
    "o-module-romeka:upload",
];

/// The media member that names a staged upload: `{"o-module-romeka:upload": "u_7f3"}`.
pub const STAGED_UPLOAD: &str = "o-module-romeka:upload";

/// The media columns one create's ingester produced, before a row exists.
pub(crate) struct Prepared {
    hydrated: resource::Hydrated,
    ingester: String,
    renderer: String,
    data: Option<Value>,
    source: Option<String>,
    media_type: Option<String>,
    storage_id: Option<String>,
    extension: Option<String>,
    sha256: Option<String>,
    size: Option<i64>,
    has_original: bool,
    has_thumbnails: bool,
    position: Option<i64>,
    lang: Option<String>,
    alt_text: Option<String>,
    /// The stored paths the ingest made, so a create whose row does not commit
    /// removes them.
    stored: Vec<String>,
}

/// Remove the files of media that get no row.
pub(crate) fn discard(api: &Api<'_>, prepared: &[Prepared]) {
    if let Some(store) = api.store() {
        for media in prepared {
            crate::import::media_in::remove(store.as_ref(), &media.stored);
        }
    }
}

pub async fn create(
    api: &Api<'_>,
    payload: &Payload,
    files: &UploadedFiles,
) -> Result<ApiResponse, ApiError> {
    let item = item(api, payload).await?;
    // Two creates naming one upload must not both ingest its bytes. The claim is
    // one UPDATE in the database, so only one of them can hold it; the other is
    // a 409 until this create releases or finishes.
    let staged = payload.str_member(STAGED_UPLOAD).map(str::to_string);
    let user = api.actor().user();
    let claim = match (&staged, user) {
        (Some(upload), Some(user)) => Some(claim_upload(api, user, upload).await?),
        _ => None,
    };
    let mut prepared = match prepare(api, payload, files, None, item.resource.owner_id).await {
        Ok(prepared) => prepared,
        Err(error) => {
            release_upload(api, claim.as_ref()).await;
            return Err(error);
        }
    };
    if prepared.position.is_none() {
        prepared.position = Some(
            with_db!(api.pool(), |db| MediaRepo::new(db)
                .next_position(item.id())
                .await)
            .map_err(db_error)?,
        );
    }
    let store = api.store().cloned();
    let row = match insert(api, &item, prepared).await {
        Ok(row) => row,
        Err(error) => {
            release_upload(api, claim.as_ref()).await;
            return Err(error);
        }
    };
    // The media row holds the bytes now, so the staged upload has served its
    // purpose; removing its row also drops the claim. A removal that fails
    // leaves a claimed row the sweep removes in 24 hours. The staged upload goes
    // after the media row is on the disk.
    if let (Some(upload), Some(user), Some(store)) = (staged, user, store)
        && api.pool().settle().await.is_ok()
    {
        let _ = with_db!(api.pool(), |db| crate::uploads::remove(
            db, &store, user, &upload
        )
        .await);
    }
    // `Module::saveFulltext`'s media branch: the item's text includes its media.
    fulltext::reindex(api, "items", ResourceId(row.item_id.0)).await?;
    api.read_member("media", &row.resource.id.0.to_string())
        .await
}

/// Resolve everything one media create needs before a row exists, so an item
/// create can prepare every inline entry and only then write the item.
///
/// `position` is the ordering the caller wants when the body names no
/// `position` member: an inline `o:media` entry takes its index in the array.
/// A standalone create passes none and takes the item's next free position
/// after this returns.
///
/// `item_owner` is the owner of the item the media joins, which a new media
/// holds before its own `o:owner` is read (`MediaAdapter::hydrateOwner`).
pub(crate) async fn prepare(
    api: &Api<'_>,
    payload: &Payload,
    files: &UploadedFiles,
    position: Option<i64>,
    item_owner: Option<UserId>,
) -> Result<Prepared, ApiError> {
    // `hydrateEntity` validates the request before it hydrates, so a body with
    // no usable `o:ingester` is refused before a value is read.
    let ingester = ingester_name(payload)?;
    // A value that names no resource is a 404 `findEntity` throws during
    // hydration; the ingester is the only step with a side effect, so the
    // shared hydrate runs first and nothing is stored for a body whose values
    // are already refused.
    let owned = resource::Owned {
        before: item_owner,
        ..OWNED
    };
    let hydrated = resource::hydrate(api, payload, CONTROL, owned, None, false).await?;
    let Some(store) = api.store().cloned() else {
        return Err(ApiError::internal("the media write reached no file store"));
    };
    let request = IngestRequest::new(payload.object().clone()).with_shared_files(Arc::clone(files));
    let defer = defers_derivatives(&ingester, payload);
    // `MediaAdapter::hydrate` sets `source` from `o:source` before the ingester
    // runs, and an ingester overwrites it only when the body named none.
    let source = payload.str_member("o:source").map(str::to_string);
    let validation = crate::settings::file_validation(api.pool())
        .await
        .map_err(db_error)?;
    if let Some(upload) = payload.str_member(STAGED_UPLOAD) {
        if ingester != "upload" {
            return Err(validation_error(
                STAGED_UPLOAD,
                messages::MEDIA_UPLOAD_INGESTER,
            ));
        }
        let arrived = staged(api, store, validation, upload).await?;
        return prepared_from(payload, &ingester, source, hydrated, arrived, position);
    }
    let policy = crate::settings::address_policy(api.pool())
        .await
        .map_err(db_error)?;
    let http = HttpClient::new().with_address_policy(policy);
    let (draft, errors) = ingest(
        Arc::clone(&store),
        ingester.clone(),
        request,
        source,
        validation,
        http,
        defer,
    )
    .await?;
    let stored = crate::import::media_in::stored_paths(&draft);
    if !errors.is_empty() {
        crate::import::media_in::remove(store.as_ref(), &stored);
        return Err(ingest_errors(&errors));
    }
    Ok(Prepared {
        hydrated,
        data: media_data(payload, &ingester, &draft.data),
        renderer: draft.row.renderer.clone(),
        ingester,
        source: draft.row.source,
        media_type: draft.row.media_type,
        storage_id: draft.row.storage_id,
        extension: draft.row.extension,
        sha256: draft.row.sha256,
        size: draft.row.size,
        has_original: draft.row.has_original,
        has_thumbnails: draft.row.has_thumbnails,
        position: payload.int_member("position").or(position),
        lang: payload.str_member("o:lang").map(str::to_string),
        alt_text: payload.str_member("o:alt_text").map(str::to_string),
        stored,
    })
}

/// Ingest the bytes of the caller's staged upload, through the import's
/// streaming path. Above 64 MiB the file never sits in memory; a failed
/// ingest leaves the store as it was.
async fn staged(
    api: &Api<'_>,
    store: Arc<dyn Store>,
    validation: FileValidation,
    upload: &str,
) -> Result<crate::import::media_in::Arrived, ApiError> {
    use crate::import::media_in::{ArrivalError, arrive_read};

    let Some(user) = api.actor().user() else {
        return Err(upload_missing(upload));
    };
    let row = with_db!(api.pool(), |db| UserUploadRepo::new(db)
        .get(user, upload)
        .await)
    .map_err(db_error)?
    .ok_or_else(|| upload_missing(upload))?;
    if !row.is_complete() {
        return Err(ApiError::Conflict {
            message: messages::media_upload_incomplete(row.received, row.length),
        });
    }
    let arrived = tokio::task::spawn_blocking(move || {
        let body = crate::uploads::bytes(store.as_ref(), &row)
            .map_err(|error| ArrivalError::Unreadable(error.to_string()))?;
        arrive_read(
            store.as_ref(),
            &validation,
            Box::new(body),
            row.length,
            &row.path,
        )
    })
    .await
    .map_err(|error| ApiError::internal(format!("the staged upload did not finish: {error}")))?;
    arrived.map_err(|error| match error {
        ArrivalError::Refused(reason) => validation_error(STAGED_UPLOAD, &reason),
        ArrivalError::Unreadable(reason) | ArrivalError::Store(reason) => {
            ApiError::internal(format!("the staged upload could not be read: {reason}"))
        }
    })
}

/// Take the upload for this create, mapping the refusal.
async fn claim_upload(
    api: &Api<'_>,
    user: UserId,
    upload: &str,
) -> Result<crate::uploads::Claim, ApiError> {
    use crate::uploads::ClaimError;

    let now = chrono::Utc::now().naive_utc();
    with_db!(api.pool(), |db| crate::uploads::claim(
        db, user, upload, now
    )
    .await)
    .map_err(|error| match error {
        ClaimError::Missing => upload_missing(upload),
        ClaimError::Busy => ApiError::Conflict {
            message: messages::media_upload_busy(upload),
        },
        ClaimError::Db(error) => db_error(error),
    })
}

/// Give a claimed upload back, so a failed create leaves it retryable.
async fn release_upload(api: &Api<'_>, claim: Option<&crate::uploads::Claim>) {
    if let Some(claim) = claim {
        let _ = with_db!(api.pool(), |db| crate::uploads::release(db, claim).await);
    }
}

fn upload_missing(upload: &str) -> ApiError {
    ApiError::not_found(messages::media_upload_not_found(upload))
}

/// The media a staged upload's bytes make, with the request's own values.
fn prepared_from(
    payload: &Payload,
    ingester: &str,
    source: Option<String>,
    hydrated: resource::Hydrated,
    arrived: crate::import::media_in::Arrived,
    position: Option<i64>,
) -> Result<Prepared, ApiError> {
    let Some(file) = arrived.file else {
        return Err(ApiError::internal(
            "the staged upload produced no stored file",
        ));
    };
    Ok(Prepared {
        hydrated,
        data: arrived.data,
        renderer: arrived.renderer,
        ingester: ingester.to_string(),
        source: source.or(arrived.source),
        media_type: file.media_type,
        storage_id: Some(file.storage_id),
        extension: file.extension,
        sha256: file.sha256,
        size: file.size,
        has_original: true,
        has_thumbnails: file.has_thumbnails,
        position: payload.int_member("position").or(position),
        lang: payload.str_member("o:lang").map(str::to_string),
        alt_text: payload.str_member("o:alt_text").map(str::to_string),
        stored: arrived.stored,
    })
}

/// Drive one ingester off the async worker.
///
/// Every ingester is synchronous, because upstream's are and the port's HTTP
/// seam is: a `url` or `iiif` create would otherwise hold its tokio worker for
/// the length of a fetch and stall every other request the worker carries.
async fn ingest(
    store: Arc<dyn Store>,
    ingester: String,
    request: IngestRequest,
    source: Option<String>,
    validation: FileValidation,
    http: HttpClient,
    defer: bool,
) -> Result<(MediaDraft, ErrorStore), ApiError> {
    tokio::task::spawn_blocking(move || {
        run_ingester(
            store.as_ref(),
            &ingester,
            request,
            source,
            &validation,
            &http,
            defer,
        )
    })
    .await
    .map_err(|error| ApiError::internal(format!("the media ingester did not finish: {error}")))
}

/// The ingester a create names.
///
/// `MediaAdapter::validateRequest` refuses a body with no truthy `o:ingester`;
/// `Manager::get` then answers `Fallback` for a name no ingester registered, and
/// the create branch refuses the fallback with the same 422.
fn ingester_name(payload: &Payload) -> Result<String, ApiError> {
    if !payload.truthy("o:ingester") {
        return Err(validation_error(
            "o:ingester",
            messages::MEDIA_INGESTER_REQUIRED,
        ));
    }
    let Some(ingester) = payload.str_member("o:ingester").map(str::to_string) else {
        return Err(validation_error(
            "o:ingester",
            messages::MEDIA_INGESTER_REQUIRED,
        ));
    };
    if IngesterRegistry::with_defaults().find(&ingester).is_none() {
        return Err(validation_error(
            "o:ingester",
            messages::MEDIA_INGESTER_INVALID,
        ));
    }
    Ok(ingester)
}

/// Write the prepared media of a new item. When one fails, those after it get no row, so their
/// files are removed. [`insert`] settles the files of the one that failed.
pub(crate) async fn insert_all(
    api: &Api<'_>,
    item: &ItemRow,
    prepared: Vec<Prepared>,
) -> Result<(), ApiError> {
    let mut rest = prepared.into_iter();
    while let Some(media) = rest.next() {
        if let Err(error) = insert(api, item, media).await {
            discard(api, rest.as_slice());
            return Err(error);
        }
    }
    Ok(())
}

/// Write a prepared media under `item`.
///
/// Its files are removed only when the database refused the row. Once the row is there, or may be,
/// it names them: a later step that fails leaves both, and `romeka media sweep` finds a file that
/// got no row after all.
async fn insert(api: &Api<'_>, item: &ItemRow, prepared: Prepared) -> Result<MediaRow, ApiError> {
    let created = with_db!(api.pool(), |db| MediaRepo::new(db)
        .create_whole(
            &NewMedia {
                resource: prepared.hydrated.resource,
                item_id: item.id(),
                ingester: prepared.ingester,
                renderer: prepared.renderer,
                data: prepared.data,
                source: prepared.source,
                media_type: prepared.media_type,
                storage_id: prepared.storage_id,
                extension: prepared.extension,
                sha256: prepared.sha256,
                size: prepared.size,
                has_original: prepared.has_original,
                has_thumbnails: prepared.has_thumbnails,
                position: prepared.position,
                lang: prepared.lang,
                alt_text: prepared.alt_text,
            },
            &prepared.hydrated.values
        )
        .await);
    let row = match created {
        Ok(row) => row,
        Err(error) => {
            if error.stored_nothing()
                && let Some(store) = api.store()
            {
                crate::import::media_in::remove(store.as_ref(), &prepared.stored);
            }
            return Err(db_error(error));
        }
    };
    // A media this build created outside an import gets its derivatives from
    // the worker, not from this request. Its access copy is decided from the
    // file just stored and recorded as a second row, which that worker leaves
    // alone until D3 and D4 add the one that makes it.
    let Some(store) = api.store() else {
        return Err(ApiError::internal("the media write reached no file store"));
    };
    crate::derivatives::enqueue(api.pool(), store, &row).await?;
    Ok(row)
}

/// Whether this create leaves its derivatives to the worker.
///
/// `upload` always stores the file it was given, and `url` stores the body
/// unless the body says `store_original: false`. The other ingesters either
/// store no original (an embed, an HTML media, a IIIF reference) or download a
/// thumbnail of something they do not keep, which a job could not re-read.
fn defers_derivatives(ingester: &str, payload: &Payload) -> bool {
    match ingester {
        "upload" => true,
        "url" => !payload.has("store_original") || payload.truthy("store_original"),
        _ => false,
    }
}

/// Drive one ingester over one request. Its caller is [`ingest`], which puts it
/// on the blocking pool because every ingester is synchronous.
fn run_ingester(
    store: &dyn Store,
    ingester: &str,
    request: IngestRequest,
    source: Option<String>,
    validation: &FileValidation,
    http: &HttpClient,
    defer: bool,
) -> (MediaDraft, ErrorStore) {
    let registry = IngesterRegistry::with_defaults();
    let implementation = registry.get(ingester);
    let mut draft = MediaDraft::new(CoreMedia::new(
        CoreMediaId::new(0),
        CoreItemId::new(0),
        ingester.to_string(),
        implementation.renderer().to_string(),
        Timestamp::from_naive(NaiveDateTime::default()),
    ));
    draft.row.source = source;
    let purifier = HtmlPurifier;
    let image_thumbnailer = ImageThumbnailer;
    let deferred = crate::derivatives::DeferredThumbnails;
    let thumbnailer: &dyn Thumbnailer = if defer { &deferred } else { &image_thumbnailer };
    let oembed = Oembed::new(OembedAllowList::shipped());
    let env = IngestEnv {
        store,
        http,
        purifier: &purifier,
        thumbnailer,
        oembed: &oembed,
        validation,
    };
    let mut errors = ErrorStore::default();
    implementation.ingest(&mut draft, &request, &env, &mut errors);
    (draft, errors)
}

/// The `data` a create stores.
///
/// `Ingester\Html::ingest` keeps the whole request content and purifies the
/// `html` member, so a body with a top-level `html` stores that. Every other
/// ingester writes its own typed payload or none, and `MediaAdapter::hydrate`
/// falls back to the `data` member the body carried.
fn media_data(payload: &Payload, ingester: &str, draft: &MediaData) -> Option<Value> {
    if ingester == "html"
        && let Some(html) = payload.get("html").and_then(Value::as_str)
    {
        let mut content = payload.php_object();
        content.insert(
            "html".to_string(),
            Value::String(omeka_core::purify::purify(html)),
        );
        return Some(Value::Object(content));
    }
    if !matches!(draft, MediaData::None) {
        return Some(draft.to_value());
    }
    data_member(payload, ingester)
}

/// The stored `data` member. The `html` ingester purifies its body the way
/// `Media\Ingester\Html::ingest` does (`Media/Ingester/Html.php:49`); every
/// other ingester stores the payload as received.
fn data_member(payload: &Payload, ingester: &str) -> Option<Value> {
    let data = payload.get("data").map(php_json);
    if ingester != "html" {
        return data;
    }
    let Some(Value::Object(mut map)) = data else {
        return data;
    };
    if let Some(Value::String(html)) = map.get("html") {
        let purified = omeka_core::purify::purify(html);
        map.insert("html".to_string(), Value::String(purified));
    }
    Some(Value::Object(map))
}

/// The ingester errors as the 422 document, keyed the way the ingester added
/// them (`error`, `ingest_url`, `o:source`).
fn ingest_errors(errors: &ErrorStore) -> ApiError {
    let mut map = ValidationErrors::new();
    for error in errors.errors() {
        map.entry(error.key.clone())
            .or_default()
            .push(error.message.clone());
    }
    ApiError::Validation(map)
}

/// The media a write names, once `authorize` allows its owner. A caller who may change the media
/// but may not see its item gets the 404 a read gets: upstream finds the media of an update or a
/// delete through `Module::filterMedia` too, and both answer with its document.
async fn writable(
    api: &Api<'_>,
    raw_id: &str,
    authorize: impl Fn(Option<UserId>) -> Result<(), ApiError>,
) -> Result<MediaRow, ApiError> {
    let id = MediaId(parse_id(MEDIA_CLASS, raw_id)?);
    let seen = with_db!(api.pool(), |db| MediaRepo::new(db)
        .get_visible(id, media_visibility(api.actor()))
        .await)
    .map_err(db_error)?;
    if let Some(row) = seen {
        authorize(row.resource.owner_id)?;
        return Ok(row);
    }
    if let Some(row) =
        with_db!(api.pool(), |db| MediaRepo::new(db).get(id).await).map_err(db_error)?
    {
        authorize(row.resource.owner_id)?;
    }
    Err(not_found(MEDIA_CLASS, raw_id))
}

pub async fn update(
    api: &Api<'_>,
    raw_id: &str,
    payload: &Payload,
    partial: bool,
) -> Result<ApiResponse, ApiError> {
    resource::decide_and_save(|| update_once(api, raw_id, payload, partial)).await
}

async fn update_once(
    api: &Api<'_>,
    raw_id: &str,
    payload: &Payload,
    partial: bool,
) -> Result<Option<ApiResponse>, ApiError> {
    let mut row = writable(api, raw_id, |owner| {
        api.authorize_resource(MEDIA_CLASS, owner)
    })
    .await?;
    let hydrated =
        resource::hydrate(api, payload, CONTROL, OWNED, Some(&row.resource), partial).await?;
    let read = AsRead {
        row: row.clone(),
        values: hydrated.read,
    };
    resource::apply(&mut row.resource, &hydrated.resource);
    let placed = row.position;
    if let Some(position) = payload.int_member("position") {
        row.position = Some(position);
    }
    if !partial || payload.has("o:lang") {
        row.lang = payload.str_member("o:lang").map(str::to_string);
    }
    if !partial || payload.has("o:alt_text") {
        row.alt_text = payload.str_member("o:alt_text").map(str::to_string);
    }
    let values = (!hydrated.keep_stored_values).then_some(hydrated.values.as_slice());
    let saved = with_db!(api.pool(), |db| MediaRepo::new(db)
        .save(&read, &row, values)
        .await);
    let Some(found) = resource::unless_changed(saved)? else {
        return Ok(None);
    };
    if !found {
        return Err(not_found(MEDIA_CLASS, raw_id));
    }
    if row.position != placed {
        // A media moved in its item's order is a change to the item too:
        // import undo keeps an item whose `modified` moved after the import.
        with_db!(api.pool(), |db| omeka_db::repos::ResourceRepo::new(db)
            .touch(&[ResourceId(row.item_id.0)])
            .await)
        .map_err(db_error)?;
    }
    fulltext::reindex(api, "items", ResourceId(row.item_id.0)).await?;
    api.read_member("media", raw_id).await.map(Some)
}

/// Delete a media: its stored bytes, then its row, its values and its resource
/// row.
pub async fn delete(api: &Api<'_>, raw_id: &str) -> Result<ApiResponse, ApiError> {
    let row = writable(api, raw_id, |owner| {
        access::resource_entity(api.actor(), MEDIA_CLASS, owner)
    })
    .await?;
    let answer = crate::read::media_document(api, &row).await?;
    remove(api, &row).await?;
    Ok(answer)
}

/// Delete a media that still is as `seen`: its rows, then its stored bytes. Here the rows go first,
/// because only their transaction can say that nobody changed the media meanwhile. Bytes the store
/// refuses to delete are an error, and `romeka media sweep` finds them.
pub(crate) async fn delete_as_seen(
    api: &Api<'_>,
    id: MediaId,
    seen: &Seen,
) -> Result<Deletion, ApiError> {
    let row = writable(api, &id.0.to_string(), |owner| {
        access::resource_entity(api.actor(), MEDIA_CLASS, owner)
    })
    .await?;
    let stamp = super::items::edit_stamp(api);
    let done = with_db!(api.pool(), |db| ImportTouchRepo::new(db)
        .delete_as_seen(ImportTarget::Media(id), seen, &stamp)
        .await)
    .map_err(db_error)?;
    if done == Deletion::Deleted {
        // The row is gone for good before its files are.
        let files = match api.pool().settle().await {
            Ok(()) => drop_files(api, &row),
            Err(error) => Err(db_error(error)),
        };
        fulltext::reindex(api, "items", ResourceId(row.item_id.0)).await?;
        files?;
    }
    Ok(done)
}

/// [`remove_with_item`], then the index row of the item, which stays.
pub(crate) async fn remove(api: &Api<'_>, row: &MediaRow) -> Result<(), ApiError> {
    remove_with_item(api, row).await?;
    // `Module::deleteFulltextMedia`: the item's index text included this media,
    // so the item is re-indexed after the media row is gone.
    fulltext::reindex(api, "items", ResourceId(row.item_id.0)).await
}

/// Remove one media row and the bytes it owns, in the order a failure should
/// leave things: the files first, so a store failure keeps a readable row.
///
/// `Item::$media` cascades remove, so an item delete reaches this for each of
/// its media; `item.primary_media_id` and any site block attachment lose the
/// reference (`ON DELETE SET NULL`). The item's index row is left as it is: it
/// goes with the item, and to write it for each media reads all the others.
pub(crate) async fn remove_with_item(api: &Api<'_>, row: &MediaRow) -> Result<(), ApiError> {
    crate::write::files::delete_media_files(api.store().map(|store| store.as_ref()), row)?;
    values::clear(api, row.resource.id).await?;
    with_db!(api.pool(), |db| MediaRepo::new(db).delete(row.id()).await).map_err(db_error)?;
    drop_made_files(api, row);
    fulltext::remove(api, "media", row.resource.id).await
}

/// Delete the bytes of a media whose row is gone.
pub(crate) fn drop_files(api: &Api<'_>, row: &MediaRow) -> Result<(), ApiError> {
    drop_made_files(api, row);
    crate::write::files::delete_media_files(api.store().map(|store| store.as_ref()), row)
}

/// Drop the tiles of a media whose row is gone, and the captions an undo would bring back.
fn drop_made_files(api: &Api<'_>, row: &MediaRow) {
    // After the row: a request that still makes a tile looks for the row once
    // the tile is stored, so either this or that request drops it.
    if let (Some(store), Some(storage_id)) = (api.store(), row.storage_id.as_deref()) {
        crate::write::files::drop_tiles(store.as_ref(), storage_id);
    }
    // A folder the store keeps is found by `romeka media sweep`, as with the tiles.
    if let Some(store) = api.store() {
        let _ = store.delete_folder(&crate::annotation::kept_folder(row.id()));
    }
}

/// The item a create names. `MediaAdapter::validateEntity` rejects a media with
/// no item; a named item that does not exist is a 404. The id is read with
/// `isset`, so a present non-numeric value reaches the lookup and is a 404.
async fn item(api: &Api<'_>, payload: &Payload) -> Result<ItemRow, ApiError> {
    let Some(raw) = payload.present_ref("o:item") else {
        return Err(validation_error("o:item", messages::MEDIA_ITEM_REQUIRED));
    };
    let Some(id) = ref_row(raw) else {
        return Err(ref_not_found(ITEM_CLASS, raw));
    };
    let Some(item) =
        with_db!(api.pool(), |db| ItemRepo::new(db).get(ItemId(id)).await).map_err(db_error)?
    else {
        return Err(ref_not_found(ITEM_CLASS, raw));
    };
    api.authorize_resource(ITEM_CLASS, item.resource.owner_id)?;
    Ok(item)
}

fn validation_error(key: &str, message: &str) -> ApiError {
    let mut errors = ValidationErrors::new();
    errors.insert(key.to_string(), vec![message.to_string()]);
    ApiError::Validation(errors)
}
