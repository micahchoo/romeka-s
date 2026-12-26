//! `romeka media derivatives`: queue the derivatives a media is missing, then
//! run the worker once in this process.
//!
//! The operator's version of what a create does: every media whose preview
//! kinds a decoder or a tool here can make gets a `romeka_media_derivative` row,
//! and one `Romeka\Job\MediaDerivatives` job drains the queue. An original in an
//! object store has no local path above the streaming limit; the worker streams
//! it out of the store, so this command makes its poster or first page where the
//! import could not.
//!
//! Unlike `romeka media thumbnails`, which stays for a one-off inline pass, this
//! command records its work in the queue and the job log, can retry a row a
//! tool failed on (`--retry`), and can make ready copies again (`--redo`).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use omeka_api::dead_jobs::worker_lock;
use omeka_api::derivatives::{DERIVATIVES_JOB, enqueue_access, preview_kind, queue_worker};
use omeka_api::jsonld::BaseUrl;
use omeka_db::ids::{JobId, MediaId};
use omeka_db::repos::{JobRepo, MediaDerivativeRepo, MediaFilter, MediaRepo, Paging};
use omeka_db::rows::{DerivativeKind, DerivativeRow, DerivativeState, MediaRow, NewDerivative};
use omeka_db::{DbPool, Location, LockAttempt, with_db};
use omeka_media::access::{AccessTarget, original_reader};
use omeka_media::file_render::ThumbnailType;
use omeka_media::store::{Store, StorePrefix};
use omeka_media::thumbnailer::{thumbnail_path, thumbnails_stored};
use omeka_media::tool::Tools;

use crate::CliError;
use crate::jobs::{JobEnv, Runner};

/// Which ready copies `--redo` makes again, by the copy's target. A bare
/// `--redo` takes every kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Redo {
    All,
    Kind(RedoKind),
}

/// The target kind a `--redo` value names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RedoKind {
    Video,
    Audio,
    Image,
    Document,
}

impl RedoKind {
    /// The word the command line uses, in the order `--help` lists them.
    pub const ALL: [Self; 4] = [Self::Video, Self::Audio, Self::Image, Self::Document];

    /// The word a reader typed.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Video => "video",
            Self::Audio => "audio",
            Self::Image => "image",
            Self::Document => "document",
        }
    }

    /// The word a reader typed, or `None` for another word.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.name() == value)
    }

    /// Whether a copy at `target` is this kind.
    #[must_use]
    pub const fn matches(self, target: AccessTarget) -> bool {
        matches!(
            (self, target),
            (Self::Video, AccessTarget::Mp4)
                | (Self::Audio, AccessTarget::M4a)
                | (Self::Image, AccessTarget::Jpeg)
                | (Self::Document, AccessTarget::Pdf)
        )
    }
}

/// How many runs `--retry` gives a copy before it leaves the copy failed. The
/// office worker passes `--retry` every hour, so without a limit an original
/// its tool can never read would cost a run on every pass for ever. A person's
/// Retry has no limit.
pub const RETRY_ATTEMPTS: u32 = 3;

/// Input for `romeka media derivatives`.
#[derive(Debug, Clone)]
pub struct DerivativeOptions {
    /// The database.
    pub database: Location,
    /// Store root (`file_store.local.base_path`). Defaults to `files` beside the database.
    pub store: Option<PathBuf>,
    /// Re-queue rows a tool failed on or skipped, instead of leaving them. A
    /// row that failed [`RETRY_ATTEMPTS`] times stays failed.
    pub retry: bool,
    /// Make ready copies again, of every kind or of one target kind. The old
    /// copy stays until the worker writes the new one over it.
    pub redo: Option<Redo>,
    /// Only this media.
    pub media: Option<u64>,
}

/// What the command found and did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DerivativeReport {
    /// Rows this run queued.
    pub queued: usize,
    /// Failed or skipped rows this run put back in the queue.
    pub retried: usize,
    /// Failed rows `--retry` left, because they failed [`RETRY_ATTEMPTS`] times.
    pub given_up: usize,
    /// Ready copies this run asked a worker to make again.
    pub redone: usize,
    /// Rows already waiting for a worker.
    pub waiting: usize,
    /// Media whose derivative was already in the store.
    pub ready: usize,
    /// Media with no derivative to make, or a row this run left settled.
    pub skipped: usize,
    /// The derivative rows after the run, of each media this run worked on or
    /// that still waits or failed. With `--media`, that media's rows always.
    pub rows: Vec<DerivativeResultRow>,
}

/// One row the command reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DerivativeResultRow {
    pub media: u64,
    pub file: Option<String>,
    pub kind: DerivativeKind,
    pub state: DerivativeState,
    pub reason: Option<String>,
}

impl DerivativeResultRow {
    fn of(media: &MediaRow, row: &DerivativeRow) -> Self {
        Self {
            media: media.id().0,
            file: media.source.clone(),
            kind: row.kind,
            state: row.state,
            reason: row.reason.clone(),
        }
    }
}

/// Queue every missing derivative, then run the worker once.
///
/// # Errors
/// A [`CliError`] when the database or the store cannot be opened, or when the
/// job row cannot be written or run. A media that cannot be backfilled is
/// reported in the [`DerivativeReport`], not here.
pub async fn run(options: &DerivativeOptions) -> Result<DerivativeReport, CliError> {
    let store =
        crate::commands::file_store::open_store(&options.database, options.store.as_deref())?;
    run_with_store(options, store).await
}

/// [`run`] over a store the caller opened, in place of the one
/// [`DerivativeOptions::store`] names.
///
/// # Errors
/// As [`run`].
pub async fn run_with_store(
    options: &DerivativeOptions,
    store: Arc<dyn Store>,
) -> Result<DerivativeReport, CliError> {
    let pool = options.database.open().await?;
    let media = selected(&pool, options.media).await?;
    let mut report = DerivativeReport::default();
    let mut shown = Vec::new();
    let mut stored = StoredThumbnails::among(media.len());
    for row in &media {
        let named = queue(&pool, &store, row, options, &mut report, &mut stored).await?;
        if named || options.media.is_some() {
            shown.push(row);
        }
    }
    // A row that waits can be one a dead worker left, and the start of a worker
    // is what takes it back.
    if report.queued + report.retried + report.redone + report.waiting > 0 {
        run_worker(&pool, Arc::clone(&store)).await?;
    }
    report.rows = finished(&pool, &shown).await?;
    Ok(report)
}

/// `--waiting`: make what waits for a tool this install has, and nothing else.
///
/// The office worker runs this each minute, so with nothing to do it costs one read of the
/// database: no write, no lock, and the store is not opened. It queues each copy the server
/// settled for want of a tool that is here, takes back a file a dead worker left, and starts the
/// one worker. It never retries a failed row and does not look at media with no row; a pass of
/// [`run`] does both. While another worker runs it leaves everything to that one.
///
/// Answers the log of the job it ran, or `None` when it ran none.
///
/// # Errors
/// As [`run`].
pub async fn run_waiting(
    database: &Location,
    store: Option<&Path>,
) -> Result<Option<String>, CliError> {
    run_waiting_with(database, || {
        crate::commands::file_store::open_store(database, store)
    })
    .await
}

/// [`run_waiting`] over a store the caller opens, when it is needed.
///
/// # Errors
/// As [`run`].
pub async fn run_waiting_with(
    database: &Location,
    open_store: impl FnOnce() -> Result<Arc<dyn Store>, CliError>,
) -> Result<Option<String>, CliError> {
    let pool = database.open().await?;
    let commands = Tools::on_path().derivative_commands();
    if !with_db!(&pool, |db| MediaDerivativeRepo::new(db)
        .work_waits(&commands, RETRY_ATTEMPTS)
        .await)?
    {
        return Ok(None);
    }
    if let LockAttempt::Held = worker_lock(&pool, DERIVATIVES_JOB)? {
        return Ok(None);
    }
    with_db!(&pool, |db| MediaDerivativeRepo::new(db)
        .queue_for_tools(&commands, RETRY_ATTEMPTS)
        .await)?;
    let Some(job) = run_worker(&pool, open_store()?).await? else {
        return Ok(None);
    };
    let row = with_db!(&pool, |db| JobRepo::new(db).get(job).await)?;
    Ok(row.and_then(|row| row.log))
}

/// The media rows the command works: one, or every row.
async fn selected(pool: &DbPool, media: Option<u64>) -> Result<Vec<MediaRow>, CliError> {
    let rows = match media {
        Some(id) => with_db!(pool, |db| MediaRepo::new(db).get(MediaId(id)).await)?
            .into_iter()
            .collect(),
        None => with_db!(pool, |db| MediaRepo::new(db)
            .list(&MediaFilter::default(), &Paging::default())
            .await)?,
    };
    Ok(rows)
}

/// Record one media's access decision, retry or redo it when asked, and count
/// both its access row and its preview row.
///
/// An audio file has no preview kind and still has an access rule, so the
/// access row is handled before the preview count returns.
///
/// `true` when the report names this media: the run changed one of its rows, or
/// one still waits or failed. A settled media is only counted.
async fn queue(
    pool: &DbPool,
    store: &Arc<dyn Store>,
    media: &MediaRow,
    options: &DerivativeOptions,
    report: &mut DerivativeReport,
    stored: &mut StoredThumbnails,
) -> Result<bool, CliError> {
    let access = access(pool, store, media, options, report).await?;
    let preview = preview(pool, store, media, options.retry, report, stored).await?;
    Ok(access || preview)
}

/// Decide what a browser needs for this original, record it, and count the row
/// this run left.
async fn access(
    pool: &DbPool,
    store: &Arc<dyn Store>,
    media: &MediaRow,
    options: &DerivativeOptions,
    report: &mut DerivativeReport,
) -> Result<bool, CliError> {
    let id = media.id();
    let before = with_db!(pool, |db| MediaDerivativeRepo::new(db)
        .get(id, DerivativeKind::AccessCopy)
        .await)?;
    // Deciding reads the stored file, and a row keeps its first answer, so only
    // two media need it: one with no row, and one whose words are out of date.
    let decided = match &before {
        Some(row) if !words_differ(row, media) => None,
        _ => enqueue_access(pool, store, media).await?,
    };
    let row = match before {
        Some(row) => row,
        None => {
            // A new row is queued when it waits for a command, and settled when
            // the original stands or the command is missing.
            match &decided {
                Some(decision) if decision.state == DerivativeState::Pending => {
                    report.queued += 1;
                }
                Some(_) => report.skipped += 1,
                None => {}
            }
            return Ok(decided.is_some());
        }
    };
    if options.retry {
        if with_db!(pool, |db| MediaDerivativeRepo::new(db)
            .retry_within(id, DerivativeKind::AccessCopy, RETRY_ATTEMPTS)
            .await)?
        {
            report.retried += 1;
            return Ok(true);
        }
        if row.state == DerivativeState::Failed {
            report.given_up += 1;
            return Ok(true);
        }
    }
    if let Some(redo) = options.redo
        && redo_matches(media, redo)
        && with_db!(pool, |db| MediaDerivativeRepo::new(db)
            .redo(id, DerivativeKind::AccessCopy)
            .await)?
    {
        report.redone += 1;
        return Ok(true);
    }
    Ok(count(report, row.state) || decided.is_some())
}

/// Whether a row settled on the original names another reader than its type has
/// now. A row with a tool is settled for want of that tool, and keeps its words.
fn words_differ(row: &DerivativeRow, media: &MediaRow) -> bool {
    let reader = original_reader(media.media_type.as_deref(), media.extension.as_deref());
    row.state == DerivativeState::None
        && row.tool.is_none()
        && row.reason.as_deref() != Some(reader.reason())
}

/// Queue one media's preview, or count the row it has.
async fn preview(
    pool: &DbPool,
    store: &Arc<dyn Store>,
    media: &MediaRow,
    retry: bool,
    report: &mut DerivativeReport,
    stored: &mut StoredThumbnails,
) -> Result<bool, CliError> {
    let Some(kind) = preview_kind(media) else {
        report.skipped += 1;
        return Ok(false);
    };
    let id = media.id();
    let existing = with_db!(pool, |db| MediaDerivativeRepo::new(db).get(id, kind).await)?;
    let Some(row) = existing else {
        // No row: a media the import made, or one older than this table. The
        // store decides whether it needs anything.
        if stored.hold(store.as_ref(), media) {
            report.ready += 1;
            return Ok(false);
        }
        with_db!(pool, |db| MediaDerivativeRepo::new(db)
            .enqueue(&NewDerivative { media_id: id, kind })
            .await)?;
        report.queued += 1;
        return Ok(true);
    };
    if retry && row.state == DerivativeState::Failed {
        if with_db!(pool, |db| MediaDerivativeRepo::new(db)
            .retry_within(id, kind, RETRY_ATTEMPTS)
            .await)?
        {
            report.retried += 1;
        } else {
            report.given_up += 1;
        }
        return Ok(true);
    }
    Ok(count(report, row.state))
}

/// Whether this media's copy is the kind a `--redo` value names.
fn redo_matches(media: &MediaRow, redo: Redo) -> bool {
    let Redo::Kind(kind) = redo else {
        return true;
    };
    let target = omeka_media::access::target_of(
        media.media_type.as_deref().unwrap_or_default(),
        media.extension.as_deref(),
    )
    .unwrap_or(AccessTarget::Jpeg);
    kind.matches(target)
}

/// Count one row's state in the report's totals. `true` when the row is not
/// settled: it waits, or it failed.
fn count(report: &mut DerivativeReport, state: DerivativeState) -> bool {
    match state {
        DerivativeState::Ready => report.ready += 1,
        DerivativeState::Pending | DerivativeState::Running => report.waiting += 1,
        DerivativeState::Failed | DerivativeState::None => report.skipped += 1,
    }
    !matches!(state, DerivativeState::Ready | DerivativeState::None)
}

/// How many names a bucket answers in one listing request.
const NAMES_A_PAGE: usize = 1000;

/// Which media have their three thumbnail files in the store.
///
/// A media the import made has no preview row, so each pass asks about it again, for the files can
/// have gone since. A bucket is paid for by the request: a few media are asked about file by file,
/// and once that costs more than the listing of the three folders, the folders are listed.
struct StoredThumbnails {
    /// The media still to be asked about one by one: as many as a folder has pages.
    singly: usize,
    listed: Option<HashSet<String>>,
}

impl StoredThumbnails {
    /// For a pass over `media` media.
    fn among(media: usize) -> Self {
        Self {
            singly: media.div_ceil(NAMES_A_PAGE),
            listed: None,
        }
    }

    fn hold(&mut self, store: &dyn Store, media: &MediaRow) -> bool {
        let Some(storage_id) = media.storage_id.as_deref() else {
            return false;
        };
        if self.singly > 0 {
            self.singly -= 1;
        } else {
            let listed = self.listed.get_or_insert_with(|| {
                ThumbnailType::ALL
                    .into_iter()
                    .filter_map(|kind| store.list(StorePrefix::Thumbnail(kind).as_str()).ok())
                    .flatten()
                    .map(|file| file.storage_path)
                    .collect()
            });
            if ThumbnailType::ALL
                .into_iter()
                .all(|kind| listed.contains(&thumbnail_path(storage_id, kind)))
            {
                return true;
            }
        }
        // Not in the list, or stored since: only the store's own answer queues work.
        thumbnails_stored(store, storage_id).unwrap_or(false)
    }
}

/// Start the queue's one worker and run it in this process, as `romeka import
/// run` runs a run job. `queue_worker` composes the row only when a row this
/// install can claim is waiting and no worker already holds the queue, so the
/// command shares D1's cap with a server: when another worker holds it, this
/// run leaves the rows to that worker and its report says they are waiting.
///
/// Answers the job it ran.
async fn run_worker(pool: &DbPool, store: Arc<dyn Store>) -> Result<Option<JobId>, CliError> {
    let Some(job) = queue_worker(pool, None).await? else {
        return Ok(None);
    };
    let env = JobEnv {
        store,
        base_url: BaseUrl::parse(crate::jobs::DEFAULT_BASE_URL)
            .map_err(|error| CliError::message(error.to_string()))?,
        archive_roots: Default::default(),
        // The backfill drains its queue in this process on purpose: the operator
        // is waiting for the report.
        jobs: None,
    };
    Runner::with_env(pool, env).run(job).await?;
    Ok(Some(job))
}

/// Every derivative row of the media the report names, after the run.
async fn finished(
    pool: &DbPool,
    media: &[&MediaRow],
) -> Result<Vec<DerivativeResultRow>, CliError> {
    let mut rows = Vec::new();
    for row in media {
        let derivatives = with_db!(pool, |db| MediaDerivativeRepo::new(db)
            .for_media(row.id())
            .await)?;
        for derivative in &derivatives {
            rows.push(DerivativeResultRow::of(row, derivative));
        }
    }
    Ok(rows)
}
