//! Bulk delete: items move to a trash an undo empties back into place, and a purge empties for
//! good once the trash is older than [`crate::settings::TRASH_DAYS`] or an administrator asks.
//! A delete of media or of item sets ([`TrashKind`]) moves each ticked media, or set, alone into
//! the same trash: the admin's media page and set place trash one that way.
//!
//! Each record is one transaction (`BulkRepo::trash_target`): its rows go, and its trash snapshot
//! is written with the target, so the record is in place or in the trash. The files of a chunk of
//! records then move to `trash/<path>` in the store, once those transactions are on the disk
//! ([`DbPool::settle`]): one wait for the disk for the whole chunk. The two cannot share a
//! transaction, so each file move converges when it is retried: a file is at its own path or under
//! `trash/`, and a move that finds the target already there removes the leftover source. A crash
//! between the rows and the files leaves the files at their own paths, which the undo and the purge
//! both accept.
//!
//! An undo takes the records in the opposite order, so each one finds what it was linked to. It
//! moves the files of a chunk back first, waits until the store has them there for good, and then
//! moves the rows (`BulkRepo::untrash_target`); if the rows stay in the trash (an id another row
//! took), the files move back to the trash. The purge claims a run before it touches a file, so an
//! undo cannot start on a half-purged run.
//!
//! Rights: a ticked list needs `batch_delete` (author and up), everything that matches
//! `batch_delete_all` (editor and up), both re-read before each chunk; each record needs the
//! delete right its own `DELETE` checks, under its owner. Every role that may delete a media or a
//! set holds `batch_delete`, so whoever may delete one may trash it. Media and sets are named by
//! id only. An undo acts as the person who asked for it, and puts a record back only when they
//! could delete it, so an author restores her own.

use std::collections::BTreeSet;
use std::sync::Arc;

use chrono::{TimeDelta, Utc};
use omeka_core::permissions::Action;
use omeka_db::DbPool;
use omeka_db::ids::{BulkId, ItemId, ItemSetId, JobId, MediaId, UserId};
use omeka_db::repos::{BulkRepo, ItemSetRepo, MediaRepo, Trashed, Untrashed};
use omeka_db::rows::{
    BulkKind, BulkPhase, BulkRow, FailReason, HistorySource, HistoryStamp, NewBulk, TrashImage,
    TrashKind, TrashedMedia,
};
use omeka_db::with_db;
use omeka_media::store::{Spare, Store, StoreError};
use serde::Serialize;
use serde_json::Value;
use tokio::sync::Mutex;
use tokio::task::JoinHandle;

use super::BulkError;
use super::scope::{Scope, select};
use super::work::{Ground, Step, assignable, chunks, links_back, permitted};
use crate::annotation::kept_folder;
use crate::errors::ApiError;
use crate::messages;
use crate::read::Api;
use crate::read::query::media_visibility;
use crate::write::access::resource_entity;
use crate::write::files::{drop_tiles, media_paths};

/// The entity class whose delete right a record of `kind` needs.
const fn class(kind: TrashKind) -> &'static str {
    match kind {
        TrashKind::Item => "Omeka\\Entity\\Item",
        TrashKind::Media => "Omeka\\Entity\\Media",
        TrashKind::ItemSet => "Omeka\\Entity\\ItemSet",
    }
}

/// How many records the delete preview names.
const SAMPLES: usize = 5;

/// Targets a purge clears per read.
const PURGE_BATCH: i64 = 100;

/// Where the trash keeps a stored file.
#[must_use]
pub fn trash_path(path: &str) -> String {
    format!("trash/{path}")
}

/// A delete preview's answer.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeletePreview {
    pub id: u64,
    pub status: &'static str,
    pub kind: &'static str,
    /// The records the run visits: the selection, frozen.
    pub total: usize,
    /// Records the caller may not delete, which the run records as failed.
    pub denied: usize,
    /// The media that go: those of the items the caller may delete, or the media themselves.
    pub media: u64,
    /// Their originals' bytes, as each media row records its size.
    pub bytes: u64,
    /// How many days the trash keeps them before a purge empties it.
    pub trash_days: u64,
    pub samples: Vec<DeleteSample>,
}

#[derive(Debug, Serialize)]
pub struct DeleteSample {
    pub id: u64,
    pub title: Option<String>,
}

/// Whether `api`'s caller may delete a record of `kind` that `owner` owns: its `DELETE`'s right.
fn may_delete(api: &Api<'_>, kind: TrashKind, owner: Option<UserId>) -> bool {
    resource_entity(api.actor(), class(kind), owner).is_ok()
}

/// One selected record as the preview weighs it.
struct Selected {
    id: u64,
    title: Option<String>,
    owner: Option<UserId>,
    /// A media's original size in bytes.
    bytes: u64,
}

/// Freeze the selection of a delete of `kind` records and answer what it takes. Media and sets
/// are named by id; those the caller may not see are left out, as a missing one is.
pub(super) async fn preview(
    api: &Api<'_>,
    query: &Value,
    scope: &Scope,
    kind: TrashKind,
) -> Result<DeletePreview, BulkError> {
    let selected = match (kind, scope) {
        (TrashKind::Item, _) => items(api, query).await?,
        (_, Scope::Ticked(ids)) => named(api, kind, ids).await?,
        (_, Scope::Matching) => {
            return Err(BulkError::Api(ApiError::bad_request(
                messages::import_request_unreadable(
                    "a delete of media or item sets names them in \"query.id\"",
                ),
            )));
        }
    };
    let mut allowed = Vec::new();
    let mut preview = DeletePreview {
        id: 0,
        status: omeka_db::rows::BulkStatus::Previewed.as_str(),
        kind: BulkKind::Delete.as_str(),
        total: selected.len(),
        denied: 0,
        media: 0,
        bytes: 0,
        trash_days: crate::settings::trash_days(api.pool()).await?,
        samples: Vec::new(),
    };
    for record in &selected {
        if !may_delete(api, kind, record.owner) {
            preview.denied += 1;
            continue;
        }
        allowed.push(ItemId(record.id));
        if kind == TrashKind::Media {
            preview.media += 1;
            preview.bytes += record.bytes;
        }
        if preview.samples.len() < SAMPLES {
            preview.samples.push(DeleteSample {
                id: record.id,
                title: record.title.clone(),
            });
        }
    }
    if kind == TrashKind::Item {
        (preview.media, preview.bytes) = with_db!(api.pool(), |db| BulkRepo::new(db)
            .media_totals(&allowed)
            .await)?;
    }
    // A target's id sits in `item_id` whatever its kind; the run's change names the kind.
    let targets: Vec<ItemId> = selected.iter().map(|record| ItemId(record.id)).collect();
    let row = with_db!(api.pool(), |db| BulkRepo::new(db)
        .create(&NewBulk {
            owner_id: api.actor().user(),
            kind: BulkKind::Delete,
            query: query.clone(),
            change: super::BulkChange::Delete(kind).to_json(),
            items: targets,
        })
        .await)?;
    preview.id = row.id.0;
    Ok(preview)
}

/// The items `query` selects for the caller.
async fn items(api: &Api<'_>, query: &Value) -> Result<Vec<Selected>, BulkError> {
    let items = select(api, query).await?;
    let described = with_db!(api.pool(), |db| BulkRepo::new(db).described(&items).await)?;
    Ok(described
        .into_iter()
        .map(|item| Selected {
            id: item.item.0,
            title: item.title,
            owner: item.fields.owner,
            bytes: 0,
        })
        .collect())
}

/// The media or sets among `ids` that the caller sees, ascending.
async fn named(api: &Api<'_>, kind: TrashKind, ids: &[ItemId]) -> Result<Vec<Selected>, BulkError> {
    let ids: BTreeSet<u64> = ids.iter().map(|id| id.0).collect();
    let mut selected = Vec::new();
    for id in ids {
        let found = match kind {
            TrashKind::Media => with_db!(api.pool(), |db| MediaRepo::new(db)
                .get_visible(MediaId(id), media_visibility(api.actor()))
                .await)?
            .map(|row| {
                let bytes = row.size.and_then(|size| u64::try_from(size).ok());
                (row.resource, bytes.unwrap_or(0))
            }),
            TrashKind::ItemSet | TrashKind::Item => {
                with_db!(api.pool(), |db| ItemSetRepo::new(db)
                    .get(ItemSetId(id))
                    .await)?
                .map(|row| (row.resource, 0))
            }
        };
        let Some((resource, bytes)) = found else {
            continue;
        };
        if api.sees(resource.is_public, resource.owner_id) {
            selected.push(Selected {
                id,
                title: resource.title,
                owner: resource.owner_id,
                bytes,
            });
        }
    }
    Ok(selected)
}

/// The kind of record a delete run's targets are.
fn kind_of(row: &BulkRow) -> Result<TrashKind, BulkError> {
    match super::BulkChange::parse(&row.change).map_err(ApiError::internal)? {
        super::BulkChange::Delete(kind) => Ok(kind),
        super::BulkChange::Edit(_) => Err(ApiError::internal("an edit is not a delete").into()),
    }
}

/// The run of a delete: each pending record to the trash, as the run's owner, a chunk at a time.
pub(super) async fn run(
    ground: &Ground<'_>,
    row: &BulkRow,
    job: JobId,
    right: Action,
) -> Result<Step, BulkError> {
    let pool = ground.pool;
    let kind = kind_of(row)?;
    let stamp = HistoryStamp {
        user: row.owner_id,
        source: HistorySource::Bulk(row.id),
    };
    chunks(ground, row, job, BulkPhase::Run, |targets| async move {
        let api = permitted(ground, row.owner_id, right).await?;
        let mut trashed = Vec::new();
        let mut ended = Ok(());
        for target in targets {
            let outcome = with_db!(pool, |db| BulkRepo::new(db)
                .trash_target(row.id, kind, target, &stamp, |image| {
                    (!may_delete(&api, kind, image.owner())).then_some(FailReason::DeleteDenied)
                })
                .await);
            match outcome {
                Ok(Trashed::Trashed(image)) => trashed.push(image.media_files()),
                Ok(_) => {}
                // The records before it are in the trash, so their files go there too.
                Err(error) => {
                    ended = Err(error.into());
                    break;
                }
            }
        }
        trashed.retain(|files| !files.is_empty());
        if !trashed.is_empty() {
            pool.settle().await?;
        }
        for files in &trashed {
            let moved = move_to_trash(ground, files, row.id, job, BulkPhase::Run).await;
            ended = ended.and(moved);
        }
        ended
    })
    .await
}

/// The undo of a delete: each record in the trash back in place, as the person who asked. Then the
/// links that waited for a record that is back now: those of any delete run whose target says so,
/// and those of the records that this run put back before this job, which an earlier version left
/// without a word.
pub(super) async fn undo(
    ground: &Ground<'_>,
    row: &BulkRow,
    job: JobId,
    asker: Option<UserId>,
    right: Action,
) -> Result<Step, BulkError> {
    let pool = ground.pool;
    let earlier = with_db!(pool, |db| BulkRepo::new(db).restored(row.id).await)?;
    let step = chunks(ground, row, job, BulkPhase::Undo, |items| async move {
        let api = permitted(ground, asker, right).await?;
        let sites = assignable(&api).await?;
        let mut files = Vec::new();
        let mut placed = Vec::new();
        for item in items {
            if let Some(image) = files_back(ground, &api, row.id, item).await? {
                files.extend(image.media_files());
                placed.push((item, image));
            }
        }
        if !files.is_empty() {
            let paths: Vec<_> = files.iter().flat_map(paths_of).collect();
            blocking(ground.store, move |store| store.settle_names(&paths))
                .await
                .map_err(ApiError::internal)?;
        }
        for (item, image) in placed {
            put_back(ground, &api, (row.id, job), item, &image, &sites).await?;
        }
        Ok(())
    })
    .await?;
    if !matches!(step, Step::Finished) {
        return Ok(step);
    }
    let waiting = with_db!(pool, |db| BulkRepo::new(db).waiting_for_links().await)?;
    let records: BTreeSet<_> = earlier.into_iter().chain(waiting).collect();
    if records.is_empty() {
        return Ok(step);
    }
    permitted(ground, asker, right).await?;
    let stamp = HistoryStamp {
        user: asker,
        source: HistorySource::BulkUndo(row.id),
    };
    links_back(ground, row, job, &Vec::from_iter(records), &stamp).await
}

/// Move the files of a record in the trash back in place. Its snapshot, or `None` when the record
/// is not in the trash or the person who asked may not have it back.
async fn files_back(
    ground: &Ground<'_>,
    api: &Api<'_>,
    bulk: BulkId,
    item: ItemId,
) -> Result<Option<TrashImage>, BulkError> {
    let pool = ground.pool;
    let Some(image) = with_db!(pool, |db| BulkRepo::new(db).trash_image(bulk, item).await)? else {
        return Ok(None);
    };
    if !may_delete(api, image.kind, image.owner()) {
        with_db!(pool, |db| BulkRepo::new(db)
            .note_refusal(bulk, item, FailReason::UndoDenied)
            .await)?;
        return Ok(None);
    }
    move_files(ground, &image.media_files(), Toward::Place).await?;
    Ok(Some(image))
}

/// The rows of a record whose files are in place: back too, or the files go to the trash again.
async fn put_back(
    ground: &Ground<'_>,
    api: &Api<'_>,
    (bulk, job): (BulkId, JobId),
    item: ItemId,
    image: &TrashImage,
    sites: &BTreeSet<omeka_db::ids::SiteId>,
) -> Result<(), BulkError> {
    let pool = ground.pool;
    let stamp = HistoryStamp {
        user: api.actor().user(),
        source: HistorySource::BulkUndo(bulk),
    };
    match with_db!(pool, |db| BulkRepo::new(db)
        .untrash_target(bulk, item, sites, &stamp)
        .await)?
    {
        Untrashed::Kept => {
            let mut files = Vec::new();
            for media in image.media_files() {
                // A media that holds the storage id now owns the file in place.
                if !with_db!(pool, |db| BulkRepo::new(db)
                    .storage_in_use(&media.storage_id)
                    .await)?
                {
                    files.push(media);
                }
            }
            move_to_trash(ground, &files, bulk, job, BulkPhase::Undo).await?;
        }
        Untrashed::Restored { .. } | Untrashed::Settled | Untrashed::Purged => {}
    }
    Ok(())
}

/// Which way a file moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Toward {
    Trash,
    Place,
}

/// Move a record's files to the trash, as job `job` of run `bulk`. When the run was closed
/// meanwhile, copy them back: whoever works on it now may already count on them in place, and a
/// record in the trash whose files are in place too is one its undo and its purge both deal with.
/// Nothing is deleted then, since another worker may move the same files.
async fn move_to_trash(
    ground: &Ground<'_>,
    files: &[TrashedMedia],
    bulk: BulkId,
    job: JobId,
    phase: BulkPhase,
) -> Result<(), BulkError> {
    if files.is_empty() {
        return Ok(());
    }
    let moved = move_files(ground, files, Toward::Trash).await;
    let pool = ground.pool;
    if !with_db!(pool, |db| BulkRepo::new(db).works(bulk, job, phase).await)? {
        let paths: Vec<_> = files.iter().flat_map(paths_of).collect();
        blocking(ground.store, move |store| {
            for path in &paths {
                if !store.exists(path)? {
                    store.copy(&trash_path(path), path)?;
                }
            }
            Ok::<_, StoreError>(())
        })
        .await
        .map_err(ApiError::internal)?;
    }
    moved
}

fn paths_of(media: &TrashedMedia) -> Vec<String> {
    media_paths(
        Some(&media.storage_id),
        media.extension.as_deref(),
        media.has_original,
        media.has_thumbnails,
    )
}

/// Move every file of `files`, each one converging when retried. On a thread that may wait: a slow
/// store must not hold the one that writes the heartbeat.
async fn move_files(
    ground: &Ground<'_>,
    files: &[TrashedMedia],
    toward: Toward,
) -> Result<(), BulkError> {
    for media in files {
        let moves: Vec<_> = paths_of(media)
            .into_iter()
            .map(|path| {
                let trash = trash_path(&path);
                match toward {
                    Toward::Trash => (path, trash),
                    Toward::Place => (trash, path),
                }
            })
            .collect();
        let spare = match toward {
            Toward::Trash => Spare::Drop,
            Toward::Place => Spare::Keep,
        };
        let storage_id = media.storage_id.clone();
        blocking(ground.store, move |store| {
            // The trash keeps no tiles: they are made again after an undo. First, so
            // that a file that cannot move does not keep them.
            if toward == Toward::Trash {
                drop_tiles(store, &storage_id);
            }
            store.move_all(&moves, spare)
        })
        .await
        .map_err(ApiError::internal)?;
        ground.steps.took();
    }
    Ok(())
}

/// Which trash a purge empties.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PurgeScope {
    /// The runs that ended more than the trash days ago.
    Due,
    /// Every run at rest, whatever its age.
    All,
}

/// What a purge emptied. Each count is of the records whose snapshot and files it removed, a
/// purge cut short included.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Purged {
    /// The runs it claimed.
    pub runs: usize,
    pub items: usize,
    /// Media trashed alone; an item's media count with the item.
    pub media: usize,
    pub item_sets: usize,
    /// Records left in the trash because one of their files could not be deleted, or their
    /// snapshot could not be read. The next purge tries them again.
    #[serde(skip)]
    pub failed: usize,
    /// Why the first of them failed.
    #[serde(skip)]
    pub first_failure: Option<String>,
}

/// Empty the trash `scope` names: claim the runs, then delete each item's files (a file already
/// gone is no error) and its snapshot. A purge cut short goes on at the next one. A record whose
/// file the store refuses to delete keeps its snapshot, and the purge goes on with the next
/// record. It visits each record once, so it ends.
///
/// # Errors
/// A storage failure, or a store that does not answer at all; what was emptied stays emptied.
pub async fn purge(
    pool: &DbPool,
    store: &Arc<dyn Store>,
    scope: PurgeScope,
) -> Result<Purged, BulkError> {
    let runs = claim(pool, scope).await?;
    empty_claimed(pool, store, runs).await
}

/// Claim the runs `scope` names, which ends their undo, and count them.
async fn claim(pool: &DbPool, scope: PurgeScope) -> Result<usize, BulkError> {
    let before = match scope {
        PurgeScope::All => None,
        PurgeScope::Due => {
            let days = crate::settings::trash_days(pool).await?;
            let days = i64::try_from(days).unwrap_or(i64::MAX);
            Some(Utc::now().naive_utc() - TimeDelta::try_days(days).unwrap_or(TimeDelta::MAX))
        }
    };
    let runs = with_db!(pool, |db| BulkRepo::new(db).claim_purge(before).await)?;
    Ok(runs.len())
}

/// Empty every claimed run, and say that `runs` of them were claimed for this purge.
async fn empty_claimed(
    pool: &DbPool,
    store: &Arc<dyn Store>,
    runs: usize,
) -> Result<Purged, BulkError> {
    let mut purged = Purged {
        runs,
        ..Purged::default()
    };
    let mut after = None;
    loop {
        let batch = with_db!(pool, |db| BulkRepo::new(db)
            .purged_trash(after, PURGE_BATCH)
            .await)?;
        if batch.is_empty() {
            break;
        }
        // The claim ended the undo of these. It may not come back once their files are gone.
        pool.settle().await?;
        for (bulk, item, image) in batch {
            after = Some((bulk, item));
            let emptied = match image {
                Ok(image) => empty_files(pool, store, &image).await?.map(|()| image),
                Err(unreadable) => Err(unreadable.to_string()),
            };
            let image = match emptied {
                Ok(image) => image,
                Err(reason) => {
                    purged.failed += 1;
                    purged.first_failure.get_or_insert(reason);
                    continue;
                }
            };
            with_db!(pool, |db| BulkRepo::new(db)
                .clear_trash(bulk, item, &image)
                .await)?;
            *match image.kind {
                TrashKind::Item => &mut purged.items,
                TrashKind::Media => &mut purged.media,
                TrashKind::ItemSet => &mut purged.item_sets,
            } += 1;
        }
    }
    Ok(purged)
}

/// Delete a record's files from the trash, and from their own paths when no media holds them:
/// a delete cut short before its files moved left them there. The caption editions kept for its
/// media go too: until now an undo could bring the record back. The inner error is why the store
/// refused one file, at which the record's turn ends.
///
/// # Errors
/// A storage failure. A store that does not answer: every other record would wait for it too.
async fn empty_files(
    pool: &DbPool,
    store: &Arc<dyn Store>,
    image: &TrashImage,
) -> Result<Result<(), String>, BulkError> {
    for media in image.media_files() {
        let in_use = with_db!(pool, |db| BulkRepo::new(db)
            .storage_in_use(&media.storage_id)
            .await)?;
        let paths = paths_of(&media)
            .into_iter()
            .flat_map(|path| [Some(trash_path(&path)), (!in_use).then_some(path)])
            .flatten()
            .collect::<Vec<_>>();
        let emptied = blocking(store, move |store| {
            if !in_use {
                drop_tiles(store, &media.storage_id);
            }
            match store.delete_all(&paths) {
                Ok(()) => Ok(Ok(())),
                Err(refused) => store
                    .exists(&trash_path("original"))
                    .map(|_| Err(refused.to_string())),
            }
        })
        .await
        .map_err(ApiError::internal)?;
        if emptied.is_err() {
            return Ok(emptied);
        }
    }
    for id in image.media_ids().into_iter().map(MediaId) {
        let row = with_db!(pool, |db| MediaRepo::new(db).get(id).await)?;
        if row.is_none()
            && let Err(refused) =
                blocking(store, move |store| store.delete_folder(&kept_folder(id))).await
        {
            return Ok(Err(refused.to_string()));
        }
    }
    Ok(Ok(()))
}

/// Ask the store on a thread that may wait: a bucket answers over the network, and the threads
/// that run this future serve every page.
async fn blocking<T: Send + 'static>(
    store: &Arc<dyn Store>,
    ask: impl FnOnce(&dyn Store) -> T + Send + 'static,
) -> T {
    let store = Arc::clone(store);
    match tokio::task::spawn_blocking(move || ask(store.as_ref())).await {
        Ok(answer) => answer,
        Err(failed) => match failed.try_into_panic() {
            Ok(panic) => std::panic::resume_unwind(panic),
            // The runtime ends, and this future with it.
            Err(_) => std::future::pending().await,
        },
    }
}

/// `POST /api/romeka/bulk/trash/purge`: an administrator empties every trash at rest now. It is
/// a task of its own, which goes on to its end whoever waits for it: the runs are claimed, so
/// there is no way back to offer. It claims them at once, so what goes to the trash later stays
/// there, and deletes files when it has its `turn`, so two do not ask the store for the same ones.
///
/// The task fails on a storage failure, and on records it had to leave, after it emptied the rest.
///
/// # Errors
/// 403 for any other caller.
pub fn empty_trash(
    api: &Api<'_>,
    turn: Arc<Mutex<()>>,
) -> Result<JoinHandle<Result<Purged, BulkError>>, BulkError> {
    if !api.actor().is_admin() {
        return Err(BulkError::Api(ApiError::PermissionDenied {
            message: messages::permission_denied("purge", "Romeka\\Entity\\Bulk"),
        }));
    }
    let store = api
        .store()
        .ok_or_else(|| ApiError::internal("the trash cannot be emptied without a file store"))?;
    let (pool, store) = (api.pool().clone(), Arc::clone(store));
    Ok(tokio::spawn(async move {
        let runs = claim(&pool, PurgeScope::All).await?;
        let _turn = turn.lock().await;
        let purged = empty_claimed(&pool, &store, runs).await?;
        match &purged.first_failure {
            Some(reason) => Err(ApiError::internal(format!(
                "records the purge had to leave in the trash: {}. The first reason: {reason}",
                purged.failed
            ))
            .into()),
            None => Ok(purged),
        }
    }))
}
