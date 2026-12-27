//! A media record's bytes into the store, before its row commits
//! (`docs/import-v2.md`, "Per record", "Evidence" and "URL sources").
//!
//! A file of at most [`WHOLE_LIMIT`] bytes takes the upload ingester's path:
//! `omeka_media::ingest::ingest_file` sniffs, validates, stores the original
//! and makes the thumbnails. A larger file never sits in memory: it is
//! sniffed from its first [`SNIFF_BYTES`], validated, and streamed into the
//! store through [`Store::put_stream`] while its SHA-256 is computed. A
//! TIFF or JPEG of that size gets its thumbnails from a second, bounded
//! read of the stored original (`ImageThumbnailer::derivatives_from_reader`).
//! A video or PDF of that size gets its poster or first page from the
//! external tool, run on the folder file; a staged file and a URL body have
//! no local path, so they get none (`romeka media thumbnails` backfills).
//! Any other type gets none. A staged file (an upload) takes the same paths,
//! read through the store instead of the disk.
//!
//! A URL record runs its ingester with the guarded HTTP client the caller
//! built from `settings::address_policy`. The `url` ingester's download is
//! the one that can be large, so the run fetches it here: a body that
//! declares at most [`WHOLE_LIMIT`] bytes goes to the ingester whole, and
//! any other body streams into the store like a large file, capped at the
//! client's `import_upload_max_file`.
//!
//! Everything here is blocking; the run calls it on the blocking pool. Each
//! function answers what it stored, so the run removes those bytes when the
//! record's transaction does not commit.

use std::fs::File;
use std::io::{self, Cursor, Read};
use std::path::Path;
use std::sync::Mutex;

use chrono::NaiveDateTime;
use omeka_core::ids::{ItemId as CoreItemId, MediaId as CoreMediaId};
use omeka_core::resource::{Media as CoreMedia, Timestamp};
use omeka_db::rows::StoredFile;
use omeka_media::HttpClient;
use omeka_media::IngesterRegistry;
use omeka_media::data::MediaData;
use omeka_media::file_render::ThumbnailType;
use omeka_media::http::{FetchError, HttpFetch, HttpResponse};
use omeka_media::ingest::{
    ErrorStore, HtmlPurifier, IngestEnv, IngestFile, IngestFlags, IngestRequest, MediaDraft,
    ingest_file,
};
use omeka_media::media_type::{detected_media_type_of, extension_for_media_type};
use omeka_media::oembed::{Oembed, OembedAllowList};
use omeka_media::store::{
    Store, StorePrefix, extension_from_source_name, new_storage_id, settled_beside, storage_path,
};
use omeka_media::thumbnailer::{
    ImageThumbnailer, LARGE_SOURCE_MEDIA_TYPES, ThumbnailOutcome, generate_thumbnails_from_path,
    generate_thumbnails_from_reader, thumbnail_path,
};
use omeka_media::tool::Still;
use omeka_media::uri::HttpUri;
use omeka_media::validation::FileValidation;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::evidence::SNIFF_BYTES;
use super::staging::StoredReader;

/// The largest file read whole: "No reader loads a whole file over 64 MB
/// into memory".
pub const WHOLE_LIMIT: u64 = 64 * 1024 * 1024;

/// The ingester name a folder file is stored under, as upstream's upload
/// ingester names a file it stores.
pub const FILE_INGESTER: &str = "upload";

/// The media row facts the ingest made, and the stored paths that hold its
/// bytes.
#[derive(Debug, Clone, PartialEq)]
pub struct Arrived {
    pub file: Option<StoredFile>,
    pub ingester: String,
    pub renderer: String,
    pub data: Option<Value>,
    pub source: Option<String>,
    pub stored: Vec<String>,
}

/// Why a media record's bytes did not arrive. The run turns each into a
/// failure with a message key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArrivalError {
    /// The file could not be opened or read.
    Unreadable(String),
    /// The install's file-validation settings, or the ingester, refused it.
    Refused(String),
    /// The store did not take the bytes.
    Store(String),
}

impl ArrivalError {
    /// The run failure for a file shown as `shown`: its message key and text.
    #[must_use]
    pub fn failure(self, shown: &str) -> (&'static str, String) {
        match self {
            Self::Unreadable(reason) => (
                "import_file_unreadable",
                crate::messages::import_file_unreadable(shown, reason),
            ),
            Self::Refused(reason) => (
                "import_file_refused",
                crate::messages::import_file_refused(shown, reason),
            ),
            Self::Store(reason) => (
                "import_file_not_stored",
                crate::messages::import_file_not_stored(shown, reason),
            ),
        }
    }
}

/// Store one folder file. `name` is the file name `media.source` keeps.
///
/// # Errors
/// An [`ArrivalError`]; nothing stays in the store then.
pub fn arrive_file(
    store: &dyn Store,
    validation: &FileValidation,
    path: &Path,
    name: &str,
) -> Result<Arrived, ArrivalError> {
    arrive_file_over(store, validation, path, name, WHOLE_LIMIT)
}

/// [`arrive_file`] with the streaming limit named, so a test needs no 64 MiB
/// file.
fn arrive_file_over(
    store: &dyn Store,
    validation: &FileValidation,
    path: &Path,
    name: &str,
    whole_limit: u64,
) -> Result<Arrived, ArrivalError> {
    let unreadable = |error: io::Error| ArrivalError::Unreadable(error.to_string());
    let size = std::fs::metadata(path).map_err(unreadable)?.len();
    if size > whole_limit {
        let mut head = Vec::with_capacity(SNIFF_BYTES);
        File::open(path)
            .map_err(unreadable)?
            .take(SNIFF_BYTES as u64)
            .read_to_end(&mut head)
            .map_err(unreadable)?;
        let file = File::open(path).map_err(unreadable)?;
        return stream_file(
            store,
            validation,
            &head,
            Box::new(file),
            Some(size),
            name,
            Some(path),
        )
        .map(|arrived| arrived.with(FILE_INGESTER, Some(name.to_string())));
    }
    let bytes = std::fs::read(path).map_err(unreadable)?;
    arrive_whole(store, validation, bytes, name)
}

/// Store one staged file, read through the store from `stored`, its path
/// there. `name` is the file name `media.source` keeps.
///
/// # Errors
/// An [`ArrivalError`]; nothing new stays in the store then.
pub fn arrive_stored(
    store: &dyn Store,
    validation: &FileValidation,
    stored: &str,
    size: u64,
    name: &str,
) -> Result<Arrived, ArrivalError> {
    if size <= WHOLE_LIMIT {
        let bytes = store
            .read(stored)
            .map_err(|error| ArrivalError::Unreadable(error.to_string()))?;
        all_of(size, bytes.len() as u64)?;
        return arrive_whole(store, validation, bytes, name);
    }
    let body = StoredReader::new(store, stored.to_string(), 0..size);
    arrive_read(store, validation, Box::new(body), size, name)
}

/// Refuse a file of `found` bytes that must hold `size`: a media holds all that was sent. The person
/// has the file and can send it again.
fn all_of(size: u64, found: u64) -> Result<(), ArrivalError> {
    if found == size {
        return Ok(());
    }
    let short = format!("the file holds {found} of its {size} bytes");
    Err(ArrivalError::Unreadable(short))
}

/// Store the file `body` yields, which must hold `size` bytes. `body` is read once.
///
/// # Errors
/// As [`arrive_stored`].
pub fn arrive_read(
    store: &dyn Store,
    validation: &FileValidation,
    mut body: Box<dyn Read + '_>,
    size: u64,
    name: &str,
) -> Result<Arrived, ArrivalError> {
    let unreadable = |error: io::Error| ArrivalError::Unreadable(error.to_string());
    let mut head = Vec::new();
    if size <= WHOLE_LIMIT {
        body.read_to_end(&mut head).map_err(unreadable)?;
        all_of(size, head.len() as u64)?;
        return arrive_whole(store, validation, head, name);
    }
    (&mut body)
        .take(SNIFF_BYTES as u64)
        .read_to_end(&mut head)
        .map_err(unreadable)?;
    let body = Cursor::new(head.clone()).chain(body);
    let arrived = stream_file(
        store,
        validation,
        &head,
        Box::new(body),
        Some(size),
        name,
        None,
    )?;
    let stored = arrived.file.as_ref().and_then(|file| file.size);
    all_of(size, stored.map_or(0, i64::unsigned_abs))
        .inspect_err(|_| remove(store, &arrived.stored))?;
    Ok(arrived.with(FILE_INGESTER, Some(name.to_string())))
}

/// A file small enough to read whole, through the upload ingester's path.
fn arrive_whole(
    store: &dyn Store,
    validation: &FileValidation,
    bytes: Vec<u8>,
    name: &str,
) -> Result<Arrived, ArrivalError> {
    let mut draft = draft(FILE_INGESTER, "file");
    draft.row.source = Some(name.to_string());
    let env = Env::new();
    let ingest = IngestFile::new(bytes).with_source_name(name.to_string());
    let outcome = ingest_file(
        &env.with(store, &NoNetwork, validation),
        &mut draft,
        ingest,
        IngestFlags::default(),
    );
    let stored = stored_paths(&draft);
    if let Err(error) = outcome {
        remove(store, &stored);
        return Err(match error {
            omeka_media::ingest::IngestFileError::Refused(_) => {
                ArrivalError::Refused(error.to_string())
            }
            omeka_media::ingest::IngestFileError::UnsafeSvg(_) => {
                ArrivalError::Refused(error.to_string())
            }
            omeka_media::ingest::IngestFileError::Store(error) => {
                ArrivalError::Store(error.to_string())
            }
        });
    }
    Ok(arrived(draft, stored))
}

/// Stream a file into the store: sniffed from `head` (its first bytes),
/// validated, then `body` (the whole file, from its first byte) written
/// while its SHA-256 is computed. Thumbnails for the types in
/// `LARGE_SOURCE_MEDIA_TYPES`, read back from the store, and for the types an
/// external tool makes a still of, when `local` names the file on this
/// machine. A tool that fails leaves the original stored with no thumbnails,
/// as the upload path does.
fn stream_file(
    store: &dyn Store,
    validation: &FileValidation,
    head: &[u8],
    body: Box<dyn Read + '_>,
    size: Option<u64>,
    name: &str,
    local: Option<&Path>,
) -> Result<Arrived, ArrivalError> {
    let source_extension = extension_from_source_name(name);
    let media_type = detected_media_type_of(head, source_extension.as_deref());
    let extension =
        source_extension.or_else(|| extension_for_media_type(&media_type).map(str::to_string));
    let refusals = validation.refusals(name, &media_type, extension.as_deref());
    if !refusals.is_empty() {
        let reasons: Vec<String> = refusals.iter().map(ToString::to_string).collect();
        return Err(ArrivalError::Refused(reasons.join(" ")));
    }
    // An SVG is filtered before it is stored, and the filter reads the whole
    // document. A body this large cannot be held, so it is refused rather
    // than stored unfiltered.
    if media_type == "image/svg+xml" {
        return Err(ArrivalError::Refused(
            "Error storing the SVG: an SVG over the streaming limit cannot be filtered".to_string(),
        ));
    }
    let storage_id = new_storage_id().map_err(|error| ArrivalError::Store(error.to_string()))?;
    let original = storage_path(StorePrefix::Original, &storage_id, extension.as_deref());
    let mut reader = Hashing {
        inner: body,
        hasher: Sha256::new(),
    };
    let written = store
        .put_stream(&mut reader, size, &original, Some(&media_type))
        .map_err(|error| match error {
            omeka_media::store::StoreError::Io { source, .. } if source.get_ref().is_some() => {
                ArrivalError::Unreadable(FetchError::from_body(&source).message)
            }
            other => ArrivalError::Store(other.to_string()),
        })?;
    let sha256 = omeka_media::text::hex_encode(&reader.hasher.finalize());
    let mut stored = vec![original];
    let previews = || {
        if LARGE_SOURCE_MEDIA_TYPES.contains(&media_type.as_str()) {
            // Read back from the store, so the one code path serves a disk file,
            // a staged file and a URL body, none of which can be re-read.
            let stored_original = StoredReader::new(store, stored[0].clone(), 0..written);
            generate_thumbnails_from_reader(store, &storage_id, stored_original, Some(&media_type))
        } else if let (Some(path), Some(_)) = (local, Still::of(&media_type)) {
            generate_thumbnails_from_path(store, &storage_id, path, Some(&media_type))
        } else {
            Ok(ThumbnailOutcome::Existing)
        }
    };
    let thumbnails = settled_beside(store, &stored[0], previews)
        .and_then(|made| made)
        .map_err(|error| ArrivalError::Store(error.to_string()));
    let has_thumbnails = match thumbnails {
        Ok(outcome) => outcome == ThumbnailOutcome::Generated,
        Err(error) => {
            stored.extend(ThumbnailType::ALL.map(|kind| thumbnail_path(&storage_id, kind)));
            remove(store, &stored);
            return Err(error);
        }
    };
    if has_thumbnails {
        stored.extend(ThumbnailType::ALL.map(|kind| thumbnail_path(&storage_id, kind)));
    }
    Ok(Arrived {
        file: Some(StoredFile {
            storage_id,
            extension,
            media_type: Some(media_type),
            sha256: Some(sha256),
            size: i64::try_from(written).ok(),
            has_thumbnails,
        }),
        ingester: FILE_INGESTER.to_string(),
        renderer: "file".to_string(),
        data: None,
        source: None,
        stored,
    })
}

impl Arrived {
    fn with(mut self, ingester: &str, source: Option<String>) -> Self {
        self.ingester = ingester.to_string();
        self.source = source;
        self
    }
}

/// The `url` ingester's download (`Ingester/Url.php`), streamed when it may
/// be large: a body that declares at most [`WHOLE_LIMIT`] bytes is handed to
/// the ingester whole, so it keeps its thumbnails; any other body streams
/// into the store.
fn arrive_download(
    store: &dyn Store,
    validation: &FileValidation,
    http: &HttpClient,
    source: &str,
) -> Result<Arrived, ArrivalError> {
    let Some(uri) = HttpUri::parse(source) else {
        return Err(ArrivalError::Refused("Invalid ingest URL".to_string()));
    };
    let failed =
        |reason: String| ArrivalError::Refused(format!("Error downloading {source}: {reason}"));
    let mut response = http
        .fetch_stream(uri.raw())
        .map_err(|error| failed(error.to_string()))?;
    if !response.is_ok() {
        return Err(failed(format!("{} {}", response.status, response.reason)));
    }
    if response
        .content_length
        .is_some_and(|length| length <= WHOLE_LIMIT)
    {
        let whole = response
            .into_response()
            .map_err(|error| failed(error.to_string()))?;
        let fetched = Fetched(Mutex::new(Some(whole)));
        return run_ingester(store, validation, &fetched, "url", source);
    }
    let mut head = Vec::with_capacity(SNIFF_BYTES);
    (&mut response)
        .take(SNIFF_BYTES as u64)
        .read_to_end(&mut head)
        .map_err(|error| failed(FetchError::from_body(&error).message))?;
    let size = response.content_length;
    let name = uri
        .path()
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .to_string();
    let body = Cursor::new(head.clone()).chain(response);
    stream_file(store, validation, &head, Box::new(body), size, &name, None)
        .map(|arrived| arrived.with("url", Some(uri.raw().to_string())))
        .map_err(|error| match error {
            ArrivalError::Unreadable(reason) => failed(reason),
            other => other,
        })
}

/// One response, fetched before the ingester asked for it.
struct Fetched(Mutex<Option<HttpResponse>>);

impl HttpFetch for Fetched {
    fn fetch(&self, _url: &str) -> Result<HttpResponse, FetchError> {
        self.0
            .lock()
            .ok()
            .and_then(|mut held| held.take())
            .ok_or_else(|| FetchError::new("the response was already read"))
    }
}

/// Run a URL ingester (`url`, `html`, `youtube`, `iiif`,
/// `iiif_presentation`, `oembed`) on `source`. `http` is the guarded client.
///
/// # Errors
/// [`ArrivalError::Refused`] with the ingester's messages; nothing stays in
/// the store then.
pub fn arrive_url(
    store: &dyn Store,
    validation: &FileValidation,
    http: &HttpClient,
    ingester: &str,
    source: &str,
) -> Result<Arrived, ArrivalError> {
    if ingester == "url" {
        return arrive_download(store, validation, http, source);
    }
    run_ingester(store, validation, http, ingester, source)
}

fn run_ingester(
    store: &dyn Store,
    validation: &FileValidation,
    http: &dyn HttpFetch,
    ingester: &str,
    source: &str,
) -> Result<Arrived, ArrivalError> {
    let registry = IngesterRegistry::with_defaults();
    let Some(implementation) = registry.find(ingester) else {
        return Err(ArrivalError::Refused(format!(
            "no media ingester is named \"{ingester}\""
        )));
    };
    let request = IngestRequest::from_value(match ingester {
        "url" => json!({ "o:ingester": ingester, "ingest_url": source }),
        "html" => json!({ "o:ingester": ingester, "html": source }),
        _ => json!({ "o:ingester": ingester, "o:source": source }),
    });
    let mut draft = draft(ingester, implementation.renderer());
    let env = Env::new();
    let mut errors = ErrorStore::default();
    implementation.ingest(
        &mut draft,
        &request,
        &env.with(store, http, validation),
        &mut errors,
    );
    let stored = stored_paths(&draft);
    if errors.has_errors() {
        remove(store, &stored);
        let messages: Vec<&str> = errors
            .errors()
            .iter()
            .map(|error| error.message.as_str())
            .collect();
        return Err(ArrivalError::Refused(messages.join(" ")));
    }
    let mut arrived = arrived(draft, stored);
    if ingester == "html" {
        arrived.data = Some(json!({ "html": omeka_core::purify::purify(source) }));
    }
    Ok(arrived)
}

/// Remove stored bytes whose row did not commit. A path already gone is
/// fine; one that cannot be removed stays, and nothing else names it.
pub fn remove(store: &dyn Store, stored: &[String]) {
    for path in stored {
        let _ = store.delete(path);
    }
}

fn draft(ingester: &str, renderer: &str) -> MediaDraft {
    MediaDraft::new(CoreMedia::new(
        CoreMediaId::new(0),
        CoreItemId::new(0),
        ingester.to_string(),
        renderer.to_string(),
        Timestamp::from_naive(NaiveDateTime::default()),
    ))
}

/// The paths of what the ingest stored for `draft`.
pub(crate) fn stored_paths(draft: &MediaDraft) -> Vec<String> {
    let Some(id) = draft.row.storage_id.as_deref() else {
        return Vec::new();
    };
    let mut paths = Vec::new();
    if draft.row.has_original {
        paths.push(storage_path(
            StorePrefix::Original,
            id,
            draft.row.extension.as_deref(),
        ));
    }
    if draft.row.has_thumbnails {
        for kind in ThumbnailType::ALL {
            paths.push(storage_path(StorePrefix::Thumbnail(kind), id, Some("jpg")));
        }
    }
    paths
}

fn arrived(draft: MediaDraft, stored: Vec<String>) -> Arrived {
    let MediaDraft { row, data } = draft;
    let file = match (row.has_original, row.storage_id) {
        (true, Some(storage_id)) => Some(StoredFile {
            storage_id,
            extension: row.extension,
            media_type: row.media_type,
            sha256: row.sha256,
            size: row.size,
            has_thumbnails: row.has_thumbnails,
        }),
        _ => None,
    };
    Arrived {
        file,
        ingester: row.ingester,
        renderer: row.renderer,
        data: match data {
            MediaData::None => None,
            other => Some(other.to_value()),
        },
        source: row.source,
        stored,
    }
}

/// The parts of an [`IngestEnv`] the run owns.
struct Env {
    purifier: HtmlPurifier,
    thumbnailer: ImageThumbnailer,
    oembed: Oembed,
}

impl Env {
    fn new() -> Self {
        Self {
            purifier: HtmlPurifier,
            thumbnailer: ImageThumbnailer,
            oembed: Oembed::new(OembedAllowList::shipped()),
        }
    }

    fn with<'a>(
        &'a self,
        store: &'a dyn Store,
        http: &'a dyn HttpFetch,
        validation: &'a FileValidation,
    ) -> IngestEnv<'a> {
        IngestEnv {
            store,
            http,
            purifier: &self.purifier,
            thumbnailer: &self.thumbnailer,
            oembed: &self.oembed,
            validation,
        }
    }
}

/// A folder file is read from disk; its ingest never fetches.
struct NoNetwork;

impl HttpFetch for NoNetwork {
    fn fetch(&self, _url: &str) -> Result<HttpResponse, FetchError> {
        Err(FetchError::new(
            "a file from an archive folder is read from disk, never fetched",
        ))
    }
}

/// A reader that hashes what passes through it.
struct Hashing<R> {
    inner: R,
    hasher: Sha256,
}

impl<R: Read> Read for Hashing<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let read = self.inner.read(buf)?;
        self.hasher.update(&buf[..read]);
        Ok(read)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use omeka_media::store::FileStore;

    fn fixture(name: &str) -> Vec<u8> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/media-kinds")
            .join(name);
        std::fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
    }

    fn arrive(name: &str, bytes: &[u8]) -> (Arrived, FileStore, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("tempdir");
        let folder = dir.path().join("folder");
        std::fs::create_dir(&folder).expect("folder");
        std::fs::write(folder.join(name), bytes).expect("write");
        let store = FileStore::new(dir.path().join("files"), "/files");
        // A limit of 1 byte sends every file down the streaming path.
        let arrived = arrive_file_over(
            &store,
            &FileValidation::default(),
            &folder.join(name),
            name,
            1,
        )
        .expect("arrives");
        (arrived, store, dir)
    }

    /// A staged file that holds less than was sent makes no media.
    #[test]
    fn a_staged_file_that_is_shorter_than_its_upload_is_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = FileStore::new(dir.path(), "/files");
        store.put(b"", "staging/1/files/a", None).expect("put");
        let arrived = arrive_stored(
            &store,
            &FileValidation::Disabled,
            "staging/1/files/a",
            5,
            "a.txt",
        );
        assert!(matches!(arrived, Err(ArrivalError::Unreadable(_))));
        assert_eq!(store.list("original").expect("list").len(), 0);
    }

    /// A file over the streaming limit gets the thumbnails an upload gets.
    #[test]
    fn a_streamed_file_with_a_still_gets_its_thumbnails() {
        let cases = [
            // A video gets its poster.
            ("video.mp4", "interview.mp4", "video/mp4"),
            // A PDF gets its first page.
            ("doc.pdf", "report.pdf", "application/pdf"),
        ];
        for (source, name, media_type) in cases {
            let (arrived, store, _dir) = arrive(name, &fixture(source));

            let file = arrived.file.expect("file");
            assert_eq!(file.media_type.as_deref(), Some(media_type), "{name}");
            assert!(file.has_thumbnails, "{name}: a thumbnail was made");
            for kind in ThumbnailType::ALL {
                assert!(
                    store
                        .exists(&thumbnail_path(&file.storage_id, kind))
                        .expect("exists"),
                    "{name}: {kind:?} stored"
                );
                assert!(
                    arrived
                        .stored
                        .contains(&thumbnail_path(&file.storage_id, kind)),
                    "{name}: {kind:?}"
                );
            }
        }
    }

    /// A video the tool cannot read still imports: the original stays, with
    /// no thumbnails and nothing stored for them.
    #[test]
    fn a_video_the_tool_cannot_read_keeps_its_original_without_thumbnails() {
        let mut video = fixture("video.mp4");
        video.truncate(24);
        video.extend_from_slice(&[0xA5; 64]);
        let (arrived, store, _dir) = arrive("broken.mp4", &video);

        let file = arrived.file.expect("file");
        assert!(!file.has_thumbnails);
        assert_eq!(arrived.stored.len(), 1, "only the original");
        assert!(store.exists(&arrived.stored[0]).expect("exists"));
        assert!(
            !store
                .exists(&thumbnail_path(&file.storage_id, ThumbnailType::Large))
                .expect("exists")
        );
    }
}
