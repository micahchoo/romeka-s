//! The run: an import written exactly as Check showed it (`docs/import-v2.md`,
//! "Actions", "Lifecycle and the ledger", "Write details" and "Values").
//!
//! [`run_import`] is the body of the [`RUN_JOB`] job. The route already
//! rescanned, derived, checked the digest and moved the import to
//! `running`, so the job derives the frozen plan again against that index
//! and writes, in this order:
//!
//! 1. what the records need first: the plan's new fields (`local`
//!    vocabulary), its new item types, and the sets records name by a title
//!    no set has ([`prelude`]);
//! 2. the sites of every item an earlier attempt created (`Run::rejoin`):
//!    a worker killed after an item's unit committed and before the item
//!    joined its sites left it outside them, and its unit is never written
//!    again;
//! 3. the item-set records, then each item record with its media, then the
//!    media records of items already in the install ([`units`]). Each
//!    record's bytes reach the store before its transaction opens; the
//!    transaction holds its rows, its ledger row and, for a changed
//!    resource, its before-image. A record that fails is rolled back, its
//!    bytes are removed, and it is listed in `summary.failures`;
//! 4. the links between the import's own records ([`links`]), which need
//!    every record to exist;
//! 5. `left.csv`, into the store.
//!
//! A `delete` writes none of this: it deletes each matched resource through
//! the API ([`delete`]), and nothing it does is undoable.
//!
//! A record whose key the ledger holds is skipped, so a retry converges.
//! After each record the job proves it is alive and reads the stop request
//! (it stores a summary of many failures once a second, [`super::pace`]).
//! It also says that it is alive while a record goes on (`super::alive`), and
//! each transaction looks first whether the import is still this job's;
//! a stop ends the run `run_failed` after the record in hand. A TERM to the
//! worker ends it the same way, marked `interrupted`, so the server resumes
//! it when it boots again. The run stops too, and is not resumed, when the
//! person who pressed Run may no longer import (`super::person`).

mod delete;
mod fields;
mod links;
mod prelude;
mod units;

use std::collections::HashMap;
use std::future::{Future, poll_fn};
use std::pin::{Pin, pin};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::Poll;
use std::time::Duration;

use omeka_db::Backend;
use omeka_db::DbError;
use omeka_db::ids::{ImportId, ItemId, JobId, UserId};
use omeka_db::repos::{ImportRepo, ImportResourceRepo, JobRepo};
use omeka_db::rows::{ImportAction, ImportEnding, ImportStatus, ImportTarget};
use omeka_media::HttpClient;
use omeka_media::store::Store;
use omeka_media::validation::FileValidation;
use sqlx::{ColumnIndex, Decode, Encode, Executor, IntoArguments, Pool, Transaction, Type};

use super::alive::beside;
use super::archive::{ArchiveRoots, SourceDir};
use super::catalog_load::Owners;
use super::ledger::{Failure, Summary, Written};
use super::model::{Fate, Model, Parent, RecordId};
use super::pace::Pace;
use super::person::{Behind, Lapsed};
use super::plan::{Action, ImportPlan, Owner, PlanError, RecordKind, SourceId};
use super::preview::{Caches, Derived, PreviewError, derive_import};
use super::undo::Removal;
use super::{left, scan};

pub use fields::Lookup;

/// The job class of a run, `job.class`; its args are `{"importId": n}`.
pub const RUN_JOB: &str = "Romeka\\Job\\ImportRun";

/// What happens to an item the run created, after its record commits:
/// `site_items::attach_on_create`, which reads through the SQLite-only
/// read layer, so the caller supplies it.
pub trait SiteSync: Send + Sync {
    fn item_created<'a>(
        &'a self,
        item: ItemId,
    ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>>;
}

/// What the run asks for the media it created, before it ends: which of them need a copy that a
/// browser can play (`import::access_copies::queue`). It reads through a pool of either engine, so
/// the caller supplies it.
pub trait PlayableCopies: Send + Sync {
    /// Each decision is stored by itself, so a caller may drop this at any moment and ask again: what
    /// was decided stays, and only the rest is decided then.
    fn decide<'a>(&'a self, import: ImportId) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>>;
}

/// How often a run that decides its playable copies looks whether it may go on.
const LOOK_EVERY: Duration = Duration::from_secs(1);

/// What the run reads besides the database.
pub struct RunEnv<'a> {
    pub store: Arc<dyn Store>,
    pub roots: &'a ArchiveRoots,
    pub caches: &'a Arc<Caches>,
    /// The install's file-validation settings.
    pub validation: FileValidation,
    /// The guarded client every URL ingester fetches through.
    pub http: HttpClient,
    pub sites: &'a dyn SiteSync,
    pub copies: &'a dyn PlayableCopies,
    /// The API's delete paths, which a `delete` run deletes through.
    pub removal: &'a dyn Removal,
    /// Set when the worker's process is asked to go (a TERM): the run ends
    /// after the record in hand, as on a stop, but `interrupted`.
    pub interrupt: &'a AtomicBool,
}

/// Who pressed Run: the owner of `runner` in the plan, and the owners the
/// derive may name, as the route derived with.
#[derive(Debug, Clone, Copy)]
pub struct Runner {
    pub user: Option<UserId>,
    pub owners: Owners,
}

impl Runner {
    /// The user an owner of the plan names in this run. A user outside
    /// `owners` is the runner: the derive blocks a plan whose default owner
    /// names one, so only a role changed since the check reaches this.
    pub(crate) fn owner(self, owner: Owner) -> Option<UserId> {
        match owner {
            Owner::User(raw) if self.owners.allows(raw) => u64::try_from(raw).ok().map(UserId),
            Owner::User(_) | Owner::Runner => self.user,
        }
    }
}

/// How a run ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunEnd {
    /// At least one record is in the ledger.
    Done(Summary),
    /// Nothing committed, a stop was asked for, or the person may no longer import.
    Failed(Summary),
    /// Another worker owns the import now (a reader found this one dead).
    Lost,
}

#[derive(Debug, thiserror::Error)]
pub enum RunError {
    #[error(transparent)]
    Db(#[from] DbError),
    #[error(transparent)]
    Sql(#[from] sqlx::Error),
    #[error(transparent)]
    Derive(#[from] PreviewError),
    #[error("the frozen plan does not parse: {0}")]
    Plan(#[from] PlanError),
    #[error("{0}")]
    State(String),
    /// Another worker owns the import now. [`run_import`] answers it as [`RunEnd::Lost`].
    #[error("the import is no longer run by this job")]
    Lost,
}

/// Run import `import` as job `job`.
///
/// # Errors
/// [`RunError`] when the import is not running under this job, its plan does
/// not parse, or the database fails outside a record. A record's own failure
/// is not an error: it is listed in the summary.
pub async fn run_import<DB>(
    pool: &Pool<DB>,
    env: &RunEnv<'_>,
    import: ImportId,
    job: JobId,
) -> Result<RunEnd, RunError>
where
    DB: Backend,
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: IntoArguments<DB>,
    usize: ColumnIndex<DB::Row>,
    for<'x> bool: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> f64: Decode<'x, DB> + Type<DB>,
    for<'x> i64: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> Option<i64>: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> String: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> Option<String>: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> Vec<u8>: Decode<'x, DB> + Type<DB>,
    for<'x> Option<Vec<u8>>: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> &'x str: Encode<'x, DB> + Type<DB> + ColumnIndex<DB::Row>,
{
    let imports = ImportRepo::<DB>::new(pool);
    let row = imports
        .get(import)
        .await?
        .ok_or_else(|| RunError::State(format!("no import has the id {}", import.0)))?;
    if row.status != ImportStatus::Running || row.job_id != Some(job) {
        return Err(RunError::State(format!(
            "import {} is {} and not run by job {}",
            import.0,
            row.status.as_str(),
            job.0
        )));
    }
    let behind = Behind::of(JobRepo::<DB>::new(pool).get(job).await?.as_ref());
    let owners = match behind.standing(pool).await? {
        Ok(owners) => owners,
        Err(lapsed) => {
            // Nothing is derived yet, so the stored summary keeps what an earlier attempt did.
            if !imports.finish(import, ImportEnding::RunFailed).await? {
                return Ok(RunEnd::Lost);
            }
            return Ok(RunEnd::Failed(Summary {
                lapsed: Some(lapsed),
                ..Summary::default()
            }));
        }
    };
    let runner = Runner {
        user: behind.user(),
        owners,
    };
    let frozen = row.ran_plan.as_ref().unwrap_or(&row.plan);
    let plan = ImportPlan::from_json(&frozen.to_string())?;
    // A delete writes no record, so the value it gets here is never read.
    let action = match plan.action.action {
        Action::Create | Action::Append | Action::Delete => ImportAction::Append,
        Action::Revise => ImportAction::Revise,
        Action::Update => ImportAction::Update,
        Action::Replace => ImportAction::Replace,
    };
    let deriving = derive_import(
        pool,
        env.roots,
        &env.store,
        env.caches,
        import,
        Arc::new(plan),
        runner.owners,
        env.validation.clone(),
    );
    let derived = beside(pool, import, job, deriving).await?;
    let written = Written::from_rows(
        &ImportResourceRepo::<DB>::new(pool)
            .list(import, None)
            .await?,
    );
    let dirs = scan::source_dirs(env.roots, &derived.plan.sources);
    let staged = super::staging::stored_paths(pool, import).await?;
    let mut run = Run {
        pool,
        env,
        import,
        job,
        behind,
        runner,
        action,
        derived: &derived,
        dirs,
        staged,
        written,
        ids: HashMap::new(),
        set_ids: HashMap::new(),
        lookup: Lookup::default(),
        summary: Summary::default(),
        pace: Pace::default(),
    };
    // A retry starts where the last attempt stopped: each record the ledger
    // already holds is done, and the record loop counts only the others.
    run.summary = Summary {
        done: run
            .model()
            .kept()
            .filter(|record| run.written.holds(&record.origin.key()))
            .count(),
        total: run.model().kept().count(),
        resumed: omeka_db::repos::resumed_of(row.summary.as_ref()),
        ..Summary::default()
    };
    match beside(pool, import, job, run.go()).await {
        Err(RunError::Lost) => Ok(RunEnd::Lost),
        ended => ended,
    }
}

/// One run in progress.
struct Run<'r, DB: Backend> {
    pool: &'r Pool<DB>,
    env: &'r RunEnv<'r>,
    import: ImportId,
    job: JobId,
    behind: Behind,
    /// As [`Behind::standing`] last read it.
    runner: Runner,
    /// What a matched record does; a created record ignores it.
    action: ImportAction,
    derived: &'r Derived,
    dirs: std::collections::BTreeMap<SourceId, SourceDir>,
    /// Each staged file's store path, by its path in staging.
    staged: std::collections::BTreeMap<String, String>,
    /// The ledger as it stood, plus what this run wrote.
    written: Written,
    /// What each record of this run's model wrote.
    ids: HashMap<RecordId, ImportTarget>,
    /// The set each item-set record wrote, once those records are done.
    set_ids: HashMap<RecordId, omeka_db::ids::ItemSetId>,
    lookup: Lookup,
    summary: Summary,
    /// When the summary, which lists every failure, is stored.
    pace: Pace,
}

/// Whether the run goes on after a record.
enum Next {
    Go,
    Stop,
    Interrupt,
    Lost,
}

impl<'r, DB> Run<'r, DB>
where
    DB: Backend,
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: IntoArguments<DB>,
    usize: ColumnIndex<DB::Row>,
    for<'x> bool: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> f64: Decode<'x, DB> + Type<DB>,
    for<'x> i64: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> Option<i64>: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> String: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> Option<String>: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> Vec<u8>: Decode<'x, DB> + Type<DB>,
    for<'x> Option<Vec<u8>>: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> &'x str: Encode<'x, DB> + Type<DB> + ColumnIndex<DB::Row>,
{
    fn model(&self) -> &Model {
        &self.derived.model
    }

    async fn go(&mut self) -> Result<RunEnd, RunError> {
        // The derive before this can take minutes.
        if self.lapsed().await? {
            return self.end().await;
        }
        if self.derived.plan.action.action == Action::Delete {
            return self.delete_all().await;
        }
        self.lookup = Lookup::load(self.pool, self.model()).await?;
        self.prelude().await?;
        self.rejoin().await;
        if let Next::Lost = self.pulse().await? {
            return Ok(RunEnd::Lost);
        }
        if self.summary.lapsed.is_some() {
            return self.end().await;
        }
        let derived: &'r Derived = self.derived;
        let model = &derived.model;
        let sets = model
            .kept()
            .filter(|record| record.kind == RecordKind::ItemSet);
        let items = model
            .kept()
            .filter(|record| record.kind == RecordKind::Item);
        let loose = model.kept().filter(|record| {
            record.kind == RecordKind::Media && !matches!(record.parent, Some(Parent::Record(_)))
        });
        let order: Vec<RecordId> = sets
            .chain(items)
            .chain(loose)
            .map(|record| record.id)
            .collect();
        let mut sets_done = false;
        for id in order {
            let record = derived.model.record(id);
            if !sets_done && record.kind != RecordKind::ItemSet {
                self.set_ids = self.set_records();
                sets_done = true;
            }
            match record.kind {
                RecordKind::ItemSet => self.item_set(record).await?,
                RecordKind::Item => self.item(record).await?,
                RecordKind::Media => self.loose_media(record).await?,
            }
            match self.pulse().await? {
                Next::Go => {}
                Next::Stop | Next::Interrupt => break,
                Next::Lost => return Ok(RunEnd::Lost),
            }
        }
        if !self.summary.ended_early() {
            self.links().await?;
            // Nothing goes on with an import that is done, so this comes before.
            if let Next::Lost = self.copies().await? {
                return Ok(RunEnd::Lost);
            }
        }
        self.end().await
    }

    /// Decide which media need a playable copy. Each film is read, which takes its time, so the run
    /// asks meanwhile what it asks after each record ([`Self::pulse`]).
    async fn copies(&mut self) -> Result<Next, RunError> {
        let copies = self.env.copies;
        let mut decided = copies.decide(self.import);
        let mut ended = pin!(async {
            loop {
                tokio::time::sleep(LOOK_EVERY).await;
                match self.pulse().await {
                    Ok(Next::Go) => {}
                    ended => return ended,
                }
            }
        });
        poll_fn(|context| match decided.as_mut().poll(context) {
            Poll::Ready(()) => Poll::Ready(Ok(Next::Go)),
            Poll::Pending => ended.as_mut().poll(context),
        })
        .await
    }

    /// Read whether the import is still this job's, the stop request, the TERM
    /// and the person's rights. Then store the summary when it is due, which
    /// proves the worker is alive. What ends the run is recorded in the
    /// summary, and [`Self::end`] stores it.
    async fn pulse(&mut self) -> Result<Next, RunError> {
        let imports = ImportRepo::<DB>::new(self.pool);
        let watched = imports.watch(self.import).await?;
        if watched.worker != Some(self.job) {
            return Ok(Next::Lost);
        }
        let standing = self.behind.judge(watched.account);
        let next = if self.env.interrupt.load(Ordering::SeqCst) {
            self.summary.interrupted = Some(omeka_db::repos::stamp_now());
            Next::Interrupt
        } else if watched.stop_requested {
            self.summary.stopped = true;
            Next::Stop
        } else if self.lapses(standing) {
            Next::Stop
        } else {
            Next::Go
        };
        if self.pace.due(self.summary.failures.len()) {
            imports
                .set_summary(self.import, &self.summary.to_json())
                .await?;
        }
        Ok(next)
    }

    /// Whether the import is this job's, and keep it so until `tx` ends. Each transaction asks it
    /// first, so only one worker writes for an import, and the next one reads all that this one wrote.
    async fn hold(&self, tx: &mut Transaction<'static, DB>) -> Result<bool, DbError> {
        ImportRepo::<DB>::hold(tx, self.import, self.job).await
    }

    /// Read again what the person behind the job may do. True, and noted in
    /// the summary, when they may no longer import.
    async fn lapsed(&mut self) -> Result<bool, RunError> {
        let standing = self.behind.standing(self.pool).await?;
        Ok(self.lapses(standing))
    }

    fn lapses(&mut self, standing: Result<Owners, Lapsed>) -> bool {
        match standing {
            Ok(owners) => self.runner.owners = owners,
            Err(lapsed) => self.summary.lapsed = Some(lapsed),
        }
        self.summary.lapsed.is_some()
    }

    /// Join each item an earlier attempt created to the sites whose pool
    /// takes it. A join already made is kept as it is, so this repairs only
    /// the one a kill skipped. It runs first, so a run stopped again soon
    /// still repairs.
    async fn rejoin(&mut self) {
        let derived: &'r Derived = self.derived;
        for record in derived.model.kept() {
            if record.kind != RecordKind::Item || record.fate != Fate::Create {
                continue;
            }
            let key = record.origin.key();
            let Some(ImportTarget::Item(item)) = self.written.target(&key) else {
                continue;
            };
            if let Err(error) = self.env.sites.item_created(item).await {
                self.fail(
                    key,
                    &units::catalogue_key("import_sites_not_joined"),
                    crate::messages::import_sites_not_joined(error),
                );
            }
        }
    }

    /// Count a record this attempt wrote or failed as done.
    fn done(&mut self) {
        self.summary.done += 1;
    }

    fn fail(&mut self, record: String, key: &str, detail: String) {
        self.summary.failures.push(Failure {
            record,
            key: key.to_string(),
            detail,
        });
    }

    /// Store `left.csv` and the ending. A worker another reader found dead
    /// writes nothing, so the stored ending stays the reader's.
    async fn end(&mut self) -> Result<RunEnd, RunError> {
        let imports = ImportRepo::<DB>::new(self.pool);
        if !imports.heartbeat(self.import, self.job).await? {
            return Ok(RunEnd::Lost);
        }
        let text = left::render(self.model(), &self.summary.failures, &self.written);
        let store = Arc::clone(&self.env.store);
        let path = left::path(self.import);
        let put = move || {
            store.put(text.as_bytes(), &path, None)?;
            store.settle(&[path])
        };
        tokio::task::spawn_blocking(put)
            .await
            .map_err(|error| RunError::State(error.to_string()))?
            .map_err(|error| RunError::State(format!("left.csv was not stored: {error}")))?;
        imports
            .set_summary(self.import, &self.summary.to_json())
            .await?;
        // An earlier attempt's records are left out as `exists` on a retry,
        // so every record counts, kept or not.
        let committed = self
            .model()
            .records
            .iter()
            .any(|record| self.written.holds(&record.origin.key()));
        let ending = if committed && !self.summary.ended_early() {
            ImportEnding::Done
        } else {
            ImportEnding::RunFailed
        };
        if !imports.finish(self.import, ending).await? {
            return Ok(RunEnd::Lost);
        }
        let summary = std::mem::take(&mut self.summary);
        Ok(match ending {
            ImportEnding::Done => RunEnd::Done(summary),
            _ => RunEnd::Failed(summary),
        })
    }

    /// The created or matched resource of a record, from this run or the
    /// ledger of an earlier attempt.
    fn target_of(&self, id: RecordId) -> Option<ImportTarget> {
        if let Some(target) = self.ids.get(&id) {
            return Some(*target);
        }
        let record = self.model().record(id);
        if let Fate::Act(_) = record.fate {
            return fields::matched(record);
        }
        self.written.target(&record.origin.key())
    }
}

impl<DB: Backend> Run<'_, DB> {
    /// Where a file of a staging source is in the store, and its size.
    fn staged_file(&self, source: &SourceId, path: &str) -> Option<(String, u64)> {
        let staging = self.derived.plan.sources.iter().any(
            |plan| matches!(plan, crate::import::plan::SourcePlan::Staging { id } if id == source),
        );
        if !staging {
            return None;
        }
        let stored = self.staged.get(path)?.clone();
        let size = self
            .derived
            .stored
            .index
            .sources
            .iter()
            .find(|indexed| indexed.id == *source)?
            .walk
            .entries
            .iter()
            .find(|entry| entry.path.as_str() == path)?
            .size;
        Some((stored, size))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The write keeps the owner rule the derive checks: a runner whose role
    /// no longer lets them name another user writes their own items.
    #[test]
    fn a_runner_writes_only_an_owner_they_may_name() {
        let site_admin = Runner {
            user: Some(UserId(5)),
            owners: Owners::Only(UserId(5)),
        };
        assert_eq!(site_admin.owner(Owner::User(9)), Some(UserId(5)));
        assert_eq!(site_admin.owner(Owner::User(5)), Some(UserId(5)));
        assert_eq!(site_admin.owner(Owner::Runner), Some(UserId(5)));
        let admin = Runner {
            user: Some(UserId(1)),
            owners: Owners::Anyone,
        };
        assert_eq!(admin.owner(Owner::User(9)), Some(UserId(9)));
    }
}
