//! `Romeka\Job\ImportRun`, `Romeka\Job\ImportUndo` and
//! `Romeka\Job\ImportScan`: the import v2 jobs (`docs/import-v2.md`,
//! "Lifecycle and the ledger").
//!
//! Each reads `importId` from its args. The run's body is
//! `omeka_api::import::run::run_import`, the undo's
//! `omeka_api::import::undo::undo_import` with the API's delete paths, which
//! remove a media's files from the store. This module supplies what the run reads
//! outside the database: the store, the archive roots, the install's file
//! settings and URL guard, the site sync of a created item, and the API's
//! delete paths for a `delete` run. [`refuse_live_hand_run`] keeps a second worker
//! off an import whose worker is still alive.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use omeka_api::import::access_copies;
use omeka_api::import::preview::Caches;
use omeka_api::import::run::{PlayableCopies, RUN_JOB, RunEnd, RunEnv, SiteSync, run_import};
use omeka_api::import::scan::{SCAN_JOB, scan_import};
use omeka_api::import::undo::{ApiRemoval, Force, UNDO_JOB, UndoEnd, undo_import};
use omeka_api::messages;
use omeka_api::read::Api;
use omeka_db::DbPool;
use omeka_db::ids::{ImportId, ItemId, JobId};
use omeka_db::repos::{ImportRepo, JobRepo};
use omeka_db::rows::ImportEnding;
use omeka_db::with_db;
use omeka_media::HttpClient;

use super::{Job, JobContext, JobError, ProcessDispatch};
use crate::system_api;

fn import_id(context: &JobContext<'_>) -> Result<ImportId, JobError> {
    context
        .arg("importId")
        .and_then(serde_json::Value::as_u64)
        .map(ImportId)
        .ok_or_else(|| JobError::InvalidArgument("missing number argument \"importId\"".into()))
}

/// `Romeka\Job\ImportRun`.
pub struct ImportRun;

#[async_trait]
impl Job for ImportRun {
    fn class(&self) -> &'static str {
        RUN_JOB
    }

    async fn perform(&self, context: &JobContext<'_>) -> Result<(), JobError> {
        let import = import_id(context)?;
        let interrupt = Arc::new(AtomicBool::new(false));
        let listener = on_term(Arc::clone(&interrupt));
        let outcome = run(context, import, &interrupt).await;
        if outcome.is_err() {
            // The worker is alive and knows it failed; waiting for a reader
            // to find it dead would hold the install's one run slot.
            end_own(context, import, ImportEnding::RunFailed).await;
        }
        let end = outcome?;
        // An interrupted run leaves its playable copies to the run that goes
        // on with it, so the process ends while the TERM's grace lasts.
        let decided = match &end {
            RunEnd::Done(_) => true,
            // What the run wrote stays, so its media get their copies all the same.
            RunEnd::Failed(summary) if summary.interrupted.is_none() => {
                let copies = Copies { context };
                tokio::select! {
                    () = copies.decide(import) => true,
                    () = asked_to_end(&interrupt) => false,
                }
            }
            RunEnd::Failed(_) | RunEnd::Lost => false,
        };
        if decided {
            start_worker(context).await?;
        }
        if let Some(listener) = listener {
            listener.abort();
        }
        if let RunEnd::Failed(summary) = &end
            && let Some(lapsed) = summary.lapsed
        {
            return Err(JobError::Runtime(format!(
                "Import {} stopped: {lapsed}. An administrator can run it again.",
                import.0
            )));
        }
        let line = match &end {
            RunEnd::Done(summary) => format!(
                "Import {} done: {} of {} records, {} failed.",
                import.0,
                summary.done,
                summary.total,
                summary.failures.len()
            ),
            RunEnd::Failed(summary) if summary.interrupted.is_some() => format!(
                "Import {} was interrupted after {} of {} records: the process was asked to \
                 end. The server goes on with it when it starts.",
                import.0, summary.done, summary.total
            ),
            RunEnd::Failed(summary) if summary.stopped => {
                format!("Import {} stopped on request.", import.0)
            }
            RunEnd::Failed(summary) => format!(
                "Import {} wrote nothing: {} records failed.",
                import.0,
                summary.failures.len()
            ),
            RunEnd::Lost => format!(
                "Import {} is no longer run by this job; it stopped writing.",
                import.0
            ),
        };
        context.log(&line).await
    }
}

/// End the work of a job that failed. A job ends only its own import: one that another job works on
/// stays as it is.
async fn end_own(context: &JobContext<'_>, import: ImportId, ending: ImportEnding) {
    let _ = with_db!(context.pool, |db| {
        let imports = ImportRepo::new(db);
        match imports.heartbeat(import, context.job_id).await {
            Ok(true) => imports.finish(import, ending).await,
            other => other,
        }
    });
}

/// Set `interrupt` when the process gets a TERM, which the run reads after
/// each record. `None` where the signal cannot be listened for; the TERM then
/// ends the process as before, and the server resumes the run once it is
/// found dead.
fn on_term(interrupt: Arc<AtomicBool>) -> Option<tokio::task::JoinHandle<()>> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = signal(SignalKind::terminate()).ok()?;
        Some(tokio::spawn(async move {
            if term.recv().await.is_some() {
                interrupt.store(true, Ordering::SeqCst);
            }
        }))
    }
    #[cfg(not(unix))]
    {
        let _ = interrupt;
        None
    }
}

/// Record the playable-copy decision of each media the import created. It fails no run: a media left
/// without a decision gets a line in this job's log, and `romeka media derivatives` decides it later.
struct Copies<'c, 'p> {
    context: &'c JobContext<'p>,
}

impl PlayableCopies for Copies<'_, '_> {
    fn decide<'a>(&'a self, import: ImportId) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            let context = self.context;
            let queue = access_copies::queue(context.pool, &context.env.store, import);
            let lines: Vec<String> = match queue.await {
                Ok(queued) => queued
                    .failures
                    .iter()
                    .map(|(media, reason)| messages::import_access_failed(media.0, reason))
                    .collect(),
                Err(error) => vec![messages::import_access_unread(error)],
            };
            for line in lines {
                // The run meets the same failure at its next write.
                let _ = context.log(&line).await;
            }
        })
    }
}

/// Answers once `interrupt` is set.
async fn asked_to_end(interrupt: &AtomicBool) {
    while !interrupt.load(Ordering::SeqCst) {
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// Start the derivative worker, which waits while an import runs.
async fn start_worker(context: &JobContext<'_>) -> Result<(), JobError> {
    // A process with no command to start a job leaves the worker to the
    // server's hourly sweep, which starts it once rows are queued.
    let Some(command) = &context.env.jobs else {
        return Ok(());
    };
    let owner = with_db!(context.pool, |db| JobRepo::new(db)
        .get(context.job_id)
        .await)?
    .and_then(|job| job.owner_id);
    omeka_server::jobs::start_derivatives(
        context.pool,
        &ProcessDispatch::new(command.clone()),
        owner,
    )
    .await;
    Ok(())
}

async fn run(
    context: &JobContext<'_>,
    import: ImportId,
    interrupt: &AtomicBool,
) -> Result<RunEnd, JobError> {
    let pool = context.pool;
    let validation = omeka_api::settings::file_validation(pool).await?;
    let policy = omeka_api::settings::address_policy(pool).await?;
    let max_file = omeka_api::settings::upload_settings(pool).await?.max_file;
    let sites = Sites {
        api: system_api::load(pool).await?,
    };
    let api = system_api::load_with_store(pool, Arc::clone(&context.env.store)).await?;
    let removal = ApiRemoval { api: &api };
    let caches = Arc::new(Caches::default());
    let copies = Copies { context };
    let env = RunEnv {
        store: Arc::clone(&context.env.store),
        roots: &context.env.archive_roots,
        caches: &caches,
        validation,
        http: HttpClient::new()
            .with_address_policy(policy)
            .with_max_bytes(usize::try_from(max_file).unwrap_or(usize::MAX)),
        sites: &sites,
        copies: &copies,
        removal: &removal,
        interrupt,
    };
    with_db!(pool, |db| run_import(db, &env, import, context.job_id)
        .await)
    .map_err(|error| JobError::Runtime(error.to_string()))
}

/// `Romeka\Job\ImportUndo`; its args may carry `force`.
pub struct ImportUndo;

#[async_trait]
impl Job for ImportUndo {
    fn class(&self) -> &'static str {
        UNDO_JOB
    }

    async fn perform(&self, context: &JobContext<'_>) -> Result<(), JobError> {
        let import = import_id(context)?;
        let force = Force::from_arg(context.arg("force")).map_err(JobError::InvalidArgument)?;
        let outcome = undo(context, import, force).await;
        if outcome.is_err() {
            // As for a run: a worker that knows it failed frees the slot now.
            end_own(context, import, ImportEnding::UndoFailed).await;
        }
        let line = match outcome? {
            UndoEnd::Undone(report) => format!(
                "Import {} undone: {} removed, {} restored, {} already gone.",
                import.0,
                total(&report.removed),
                total(&report.restored),
                report.skipped.len()
            ),
            UndoEnd::PartlyUndone(report) => format!(
                "Import {} undone but for {} kept resources: {} removed, {} restored.",
                import.0,
                report.kept.len(),
                total(&report.removed),
                total(&report.restored)
            ),
            UndoEnd::Failed(report) => match &report.error {
                Some(error) => {
                    format!("Import {} was not fully undone: {}", import.0, error.detail)
                }
                None => format!("Import {} stopped undoing on request.", import.0),
            },
            UndoEnd::Lost => format!(
                "Import {} is no longer undone by this job; it stopped writing.",
                import.0
            ),
        };
        context.log(&line).await
    }
}

fn total(counts: &omeka_api::import::undo::Counts) -> usize {
    counts.items + counts.media + counts.item_sets + counts.templates + counts.properties
}

async fn undo(
    context: &JobContext<'_>,
    import: ImportId,
    force: Force,
) -> Result<UndoEnd, JobError> {
    let api = system_api::load_with_store(context.pool, Arc::clone(&context.env.store)).await?;
    let removal = ApiRemoval { api: &api };
    with_db!(context.pool, |db| undo_import(
        db,
        &removal,
        import,
        context.job_id,
        force
    )
    .await)
    .map_err(|error| JobError::Runtime(error.to_string()))
}

/// A created item joins the sites whose item pool takes it.
struct Sites<'p> {
    api: Api<'p>,
}

impl SiteSync for Sites<'_> {
    fn item_created<'a>(
        &'a self,
        item: ItemId,
    ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>> {
        Box::pin(async move {
            omeka_api::site_items::attach_on_create(&self.api, item)
                .await
                .map_err(|error| error.to_string())
        })
    }
}

/// `Romeka\Job\ImportScan`: a rescan too large for the request.
pub struct ImportScan;

#[async_trait]
impl Job for ImportScan {
    fn class(&self) -> &'static str {
        SCAN_JOB
    }

    async fn perform(&self, context: &JobContext<'_>) -> Result<(), JobError> {
        let import = import_id(context)?;
        let scanned = with_db!(context.pool, |db| scan_import(
            db,
            &context.env.archive_roots,
            &context.env.store,
            import,
        )
        .await)
        .map_err(|error| JobError::Runtime(error.to_string()))?;
        let files: usize = scanned.sources.iter().map(|source| source.files).sum();
        context
            .log(&format!("Import {} scanned: {files} files.", import.0))
            .await
    }
}

/// Refuse to run a run or undo job by hand while its import's worker is
/// alive: the job row is past `starting`, so a worker took it, and the
/// import's heartbeat is younger than `DEAD_AFTER` (2 minutes). A dispatched job is
/// still `starting` when its process begins, so it passes.
///
/// # Errors
/// [`JobError::Runtime`] naming the live import; a database error.
pub async fn refuse_live_hand_run(pool: &DbPool, job: JobId) -> Result<(), JobError> {
    let Some(row) = with_db!(pool, |db| JobRepo::new(db).get(job).await)? else {
        return Ok(());
    };
    if row.class != RUN_JOB && row.class != UNDO_JOB {
        return Ok(());
    }
    if !matches!(row.status.as_deref(), Some("in_progress" | "stopping")) {
        return Ok(());
    }
    if omeka_api::dead_jobs::beats(pool, &row).await? {
        return Err(JobError::Runtime(format!(
            "job {} works on an import and wrote a heartbeat less than 2 minutes ago; \
             wait for it to end or to stop beating",
            job.0
        )));
    }
    Ok(())
}
