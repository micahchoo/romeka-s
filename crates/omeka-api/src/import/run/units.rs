//! One record, or one item with its media, in one transaction.
//!
//! An item's media are stored first, each on its own: a file that cannot be
//! read or is refused fails that media record and no other. Then one
//! transaction writes the item (unless an earlier attempt did), every media
//! whose bytes arrived, the ledger rows, and each before-image. If it does
//! not commit, every record in it fails and the stored bytes are removed. They stay when the
//! connection was lost: `romeka media sweep` finds those that got no row after all.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::Arc;

use omeka_db::Backend;
use omeka_db::DbError;
use omeka_db::ids::{ItemId, ItemSetId, MediaId};
use omeka_db::repos::{BeforeImageRepo, ImportResourceRepo, ImportWrites, Runs};
use omeka_db::rows::{
    BeforeImage, HistorySource, HistoryStamp, ImportChange, ImportResource, ImportTarget,
    NewImportItem, NewImportItemSet, NewImportMedia, NewImportResource,
};
use sqlx::{ColumnIndex, Decode, Encode, Executor, IntoArguments, Transaction, Type};

use super::fields::{Named, id};
use super::{Run, RunError};
use crate::import::media_in::{self, ArrivalError, Arrived};
use crate::import::model::{Fate, Parent, Record, RecordId};
use crate::import::plan::RecordKind;
use crate::messages::{self, ServerMessage};

/// The registry names of every message a run failure carries; the test
/// below holds each to a registered message, so a misspelt name fails.
const FAILURE_MESSAGES: [&str; 11] = [
    "import_file_unreadable",
    "import_file_refused",
    "import_file_not_stored",
    "import_source_refused",
    "IMPORT_MEDIA_NO_SOURCE",
    "IMPORT_MEDIA_NO_ITEM",
    "IMPORT_RESOURCE_GONE",
    "import_record_not_saved",
    "import_links_not_saved",
    "import_sites_not_joined",
    "import_record_not_deleted",
];

/// The catalogue key of a registered message, by its registry name.
pub(super) fn catalogue_key(name: &'static str) -> String {
    debug_assert!(FAILURE_MESSAGES.contains(&name), "{name}");
    ServerMessage { name, pattern: "" }.key()
}

/// Why a transaction did not commit.
#[derive(Debug)]
enum UnitError {
    Db(DbError),
    /// The resource a matched record acts on is gone.
    Gone,
    /// Another worker owns the import now.
    Lost,
}

impl From<DbError> for UnitError {
    fn from(error: DbError) -> Self {
        Self::Db(error)
    }
}

impl From<sqlx::Error> for UnitError {
    fn from(error: sqlx::Error) -> Self {
        Self::Db(error.into())
    }
}

/// Commit a unit, or roll it back. Answers nothing when the database ended it because of another
/// write: the unit then runs again, and its stored bytes stay.
async fn finish<DB: Backend>(
    runs: &mut Runs,
    tx: Transaction<'static, DB>,
    wrote: Result<Wrote, UnitError>,
) -> Option<Result<Wrote, UnitError>> {
    let ended = match wrote {
        Ok(wrote) => match tx.commit().await {
            Ok(()) => return Some(Ok(wrote)),
            Err(error) => DbError::from(error),
        },
        Err(UnitError::Db(error)) => {
            drop(tx);
            error
        }
        Err(other) => return Some(Err(other)),
    };
    match runs.again(ended).await {
        Ok(()) => None,
        Err(error) => Some(Err(error.into())),
    }
}

/// One media record of a unit and what the store holds for it.
struct Media<'m> {
    record: &'m Record,
    arrived: Option<Arrived>,
}

/// What a committed unit wrote, by record.
type Wrote = Vec<(RecordId, String, ImportTarget)>;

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
    fn named(&self) -> Named<'_> {
        Named {
            lookup: &self.lookup,
            plan: &self.derived.plan,
            runner: self.runner,
            set_records: &self.set_ids,
        }
    }

    /// Every item-set record's set, for the items that name it.
    pub(super) fn set_records(&self) -> HashMap<RecordId, ItemSetId> {
        self.model()
            .kept()
            .filter(|record| record.kind == RecordKind::ItemSet)
            .filter_map(|record| match self.target_of(record.id)? {
                ImportTarget::ItemSet(id) => Some((record.id, id)),
                _ => None,
            })
            .collect()
    }

    pub(super) async fn item_set(&mut self, record: &'r Record) -> Result<(), RunError> {
        let key = record.origin.key();
        if self.written.holds(&key) {
            return Ok(());
        }
        self.done();
        let mut runs = Runs::default();
        let wrote = loop {
            let mut tx = self.pool.begin_with(DB::begin_write()).await?;
            let wrote = self.write_item_set(&mut tx, record).await;
            if let Some(wrote) = finish(&mut runs, tx, wrote).await {
                break wrote;
            }
        };
        self.settle(wrote, Vec::new(), &key).await
    }

    async fn write_item_set(
        &self,
        tx: &mut Transaction<'static, DB>,
        record: &Record,
    ) -> Result<Wrote, UnitError> {
        self.still_ours(tx).await?;
        let named = self.named();
        let sites = Named::sites(record);
        let target = match record.fate {
            Fate::Act(raw) => {
                let set: ItemSetId = id(raw).ok_or(UnitError::Gone)?;
                self.before(tx, ImportResource::ItemSet(set)).await?;
                let fields = named.changed(record, RecordKind::ItemSet);
                let slot = named.item_slots(record).sites;
                if !ImportWrites::<DB>::new(tx)
                    .apply_item_set(set, self.action, &fields, &slot)
                    .await?
                {
                    return Err(UnitError::Gone);
                }
                ImportTarget::ItemSet(set)
            }
            _ => {
                let new = NewImportItemSet {
                    fields: named.created(record),
                    is_open: false,
                    sites,
                };
                ImportTarget::ItemSet(ImportWrites::<DB>::new(tx).create_item_set(&new).await?)
            }
        };
        self.ledger(tx, record, target).await?;
        Ok(vec![(record.id, record.origin.key(), target)])
    }

    pub(super) async fn item(&mut self, record: &'r Record) -> Result<(), RunError> {
        let key = record.origin.key();
        let derived: &'r crate::import::preview::Derived = self.derived;
        let model = &derived.model;
        let mut media = Vec::new();
        for at in &record.media {
            let one = model.record(*at);
            if self.written.holds(&one.origin.key()) {
                continue;
            }
            let arrived = if one.fate == Fate::Create {
                match self.arrive(one).await? {
                    Ok(arrived) => Some(arrived),
                    Err((name, detail)) => {
                        self.done();
                        self.fail(one.origin.key(), &catalogue_key(name), detail);
                        continue;
                    }
                }
            } else {
                None
            };
            media.push(Media {
                record: one,
                arrived,
            });
        }
        if self.written.holds(&key) {
            if media.is_empty() {
                return Ok(());
            }
        } else {
            self.done();
        }
        let mut runs = Runs::default();
        let wrote = loop {
            let mut tx = self.pool.begin_with(DB::begin_write()).await?;
            let wrote = self.write_item(&mut tx, record, &media).await;
            if let Some(wrote) = finish(&mut runs, tx, wrote).await {
                break wrote;
            }
        };
        let stored = media
            .iter()
            .filter_map(|one| one.arrived.as_ref())
            .flat_map(|arrived| arrived.stored.clone())
            .collect();
        let created = wrote.as_ref().ok().and_then(|wrote| {
            wrote.iter().find_map(|(at, _, target)| match target {
                ImportTarget::Item(item) if *at == record.id && record.fate == Fate::Create => {
                    Some(*item)
                }
                _ => None,
            })
        });
        let media_count = media.len();
        self.settle(wrote, stored, &key).await?;
        self.summary.done += media_count;
        if let Some(item) = created
            && self.written.holds(&key)
            && let Err(error) = self.env.sites.item_created(item).await
        {
            self.fail(
                key,
                &catalogue_key("import_sites_not_joined"),
                messages::import_sites_not_joined(error),
            );
        }
        Ok(())
    }

    async fn write_item(
        &self,
        tx: &mut Transaction<'static, DB>,
        record: &Record,
        media: &[Media<'_>],
    ) -> Result<Wrote, UnitError> {
        self.still_ours(tx).await?;
        let named = self.named();
        let mut wrote = Vec::new();
        let (item, position) = match (self.target_of(record.id), record.fate) {
            (Some(ImportTarget::Item(item)), Fate::Create) => (item, 0),
            (_, Fate::Act(raw)) if !self.written.holds(&record.origin.key()) => {
                let item: ItemId = id(raw).ok_or(UnitError::Gone)?;
                let image = self.before(tx, ImportResource::Item(item)).await?;
                let fields = named.changed(record, RecordKind::Item);
                let slots = named.item_slots(record);
                let mut writes = ImportWrites::<DB>::new(tx);
                if !writes
                    .apply_item(item, self.action, &fields, &slots)
                    .await?
                {
                    return Err(UnitError::Gone);
                }
                writes
                    .record_history(item, Some(&image), &self.stamp())
                    .await?;
                self.ledger(tx, record, ImportTarget::Item(item)).await?;
                wrote.push((record.id, record.origin.key(), ImportTarget::Item(item)));
                (item, ImportWrites::<DB>::new(tx).last_position(item).await?)
            }
            (_, Fate::Act(raw)) => {
                let item: ItemId = id(raw).ok_or(UnitError::Gone)?;
                (item, ImportWrites::<DB>::new(tx).last_position(item).await?)
            }
            _ => {
                let new = NewImportItem {
                    fields: named.created(record),
                    item_sets: named.sets(record),
                    sites: Named::sites(record),
                };
                let mut writes = ImportWrites::<DB>::new(tx);
                let item = writes.create_item(&new).await?;
                writes.record_history(item, None, &self.stamp()).await?;
                self.ledger(tx, record, ImportTarget::Item(item)).await?;
                wrote.push((record.id, record.origin.key(), ImportTarget::Item(item)));
                (item, 0)
            }
        };
        wrote.extend(self.write_files(tx, item, media, position, record).await?);
        if record.fate == Fate::Create {
            let first = record.media.first().and_then(|first| {
                wrote
                    .iter()
                    .find(|(at, _, _)| at == first)
                    .map(|(_, _, target)| *target)
                    .or_else(|| self.target_of(*first))
            });
            if let Some(ImportTarget::Media(primary)) = first {
                ImportWrites::<DB>::new(tx)
                    .set_primary_media(item, Some(primary))
                    .await?;
            }
        }
        Ok(wrote)
    }

    /// The media of a unit, then the index row of each item that holds one of them: once for all
    /// its media, because the row holds the text of every one.
    async fn write_files(
        &self,
        tx: &mut Transaction<'static, DB>,
        item: ItemId,
        media: &[Media<'_>],
        mut position: i64,
        parent: &Record,
    ) -> Result<Wrote, UnitError> {
        let mut wrote = Vec::new();
        let mut owners = BTreeSet::new();
        for one in media {
            let (target, owner) = self
                .write_media(tx, item, one, &mut position, parent)
                .await?;
            owners.insert(owner);
            wrote.push((one.record.id, one.record.origin.key(), target));
        }
        for owner in owners {
            ImportWrites::<DB>::new(tx).index_item(owner).await?;
        }
        Ok(wrote)
    }

    /// One media under `item`. A created item numbers its media by their
    /// place in media order; an item in the install gets them after its own.
    /// Answers the item that holds the media, whose index row is still old: a
    /// matched media can be in another item than `item`.
    async fn write_media(
        &self,
        tx: &mut Transaction<'static, DB>,
        item: ItemId,
        one: &Media<'_>,
        position: &mut i64,
        parent: &Record,
    ) -> Result<(ImportTarget, ItemId), UnitError> {
        let record = one.record;
        let named = self.named();
        let (target, owner) = match (record.fate, &one.arrived) {
            (Fate::Act(raw), _) => {
                let media: MediaId = id(raw).ok_or(UnitError::Gone)?;
                self.before(tx, ImportResource::Media(media)).await?;
                let fields = named.changed(record, RecordKind::Media);
                let owner = ImportWrites::<DB>::new(tx)
                    .apply_media_of_unit(media, self.action, &fields)
                    .await?
                    .ok_or(UnitError::Gone)?;
                (ImportTarget::Media(media), owner)
            }
            (_, Some(arrived)) => {
                let place = if parent.fate == Fate::Create {
                    parent
                        .media
                        .iter()
                        .position(|at| *at == record.id)
                        .map_or(*position + 1, |at| at as i64 + 1)
                } else {
                    *position += 1;
                    *position
                };
                let new = NewImportMedia {
                    item,
                    fields: named.created(record),
                    file: arrived.file.clone(),
                    ingester: arrived.ingester.clone(),
                    renderer: arrived.renderer.clone(),
                    data: arrived.data.clone(),
                    source: arrived.source.clone(),
                    position: place,
                };
                let media = ImportWrites::<DB>::new(tx)
                    .create_media_of_unit(&new)
                    .await?;
                (ImportTarget::Media(media), item)
            }
            (_, None) => return Err(UnitError::Gone),
        };
        self.ledger(tx, record, target).await?;
        Ok((target, owner))
    }

    /// A media record of an item already in the install.
    pub(super) async fn loose_media(&mut self, record: &'r Record) -> Result<(), RunError> {
        let key = record.origin.key();
        if self.written.holds(&key) {
            return Ok(());
        }
        self.done();
        let Some(Parent::Existing(raw)) = record.parent else {
            self.fail(
                key,
                &catalogue_key("IMPORT_MEDIA_NO_ITEM"),
                messages::IMPORT_MEDIA_NO_ITEM.to_string(),
            );
            return Ok(());
        };
        let Some(item) = id::<ItemId>(raw) else {
            return Ok(());
        };
        let arrived = if record.fate == Fate::Create {
            match self.arrive(record).await? {
                Ok(arrived) => Some(arrived),
                Err((name, detail)) => {
                    self.fail(key, &catalogue_key(name), detail);
                    return Ok(());
                }
            }
        } else {
            None
        };
        let stored = arrived
            .as_ref()
            .map(|arrived| arrived.stored.clone())
            .unwrap_or_default();
        let one = Media { record, arrived };
        let media = [one];
        let mut runs = Runs::default();
        let wrote = loop {
            let mut tx = self.pool.begin_with(DB::begin_write()).await?;
            let wrote = self.write_loose(&mut tx, item, &media, record).await;
            if let Some(wrote) = finish(&mut runs, tx, wrote).await {
                break wrote;
            }
        };
        self.settle(wrote, stored, &key).await
    }

    async fn write_loose(
        &self,
        tx: &mut Transaction<'static, DB>,
        item: ItemId,
        media: &[Media<'_>],
        record: &Record,
    ) -> Result<Wrote, UnitError> {
        self.still_ours(tx).await?;
        let position = ImportWrites::<DB>::new(tx).last_position(item).await?;
        self.write_files(tx, item, media, position, record).await
    }

    /// First in each unit: a worker that lost the import writes nothing.
    async fn still_ours(&self, tx: &mut Transaction<'static, DB>) -> Result<(), UnitError> {
        if self.hold(tx).await? {
            Ok(())
        } else {
            Err(UnitError::Lost)
        }
    }

    /// Store the before-image of a resource the record changes, and answer it.
    async fn before(
        &self,
        tx: &mut Transaction<'static, DB>,
        target: ImportResource,
    ) -> Result<BeforeImage, UnitError> {
        let image = ImportWrites::<DB>::new(tx)
            .before_image(target)
            .await?
            .ok_or(UnitError::Gone)?;
        BeforeImageRepo::<DB>::put(&mut **tx, self.import, target.target(), &image.to_json())
            .await?;
        Ok(image)
    }

    /// Who and what an item's history entry names for this run.
    pub(super) fn stamp(&self) -> HistoryStamp {
        HistoryStamp {
            user: self.runner.user,
            source: HistorySource::Import(self.import),
        }
    }

    async fn ledger(
        &self,
        tx: &mut Transaction<'static, DB>,
        record: &Record,
        target: ImportTarget,
    ) -> Result<(), DbError> {
        let change = match record.fate {
            Fate::Act(_) => ImportChange::Changed,
            _ => ImportChange::Created,
        };
        ImportResourceRepo::<DB>::record(
            &mut **tx,
            self.import,
            &NewImportResource {
                target,
                record: record.origin.key(),
                change,
            },
        )
        .await?;
        Ok(())
    }

    /// Take in a unit that committed, or fail it: remove its bytes unless its rows may be there,
    /// list it. One that another worker's start ended ends the run.
    async fn settle(
        &mut self,
        wrote: Result<Wrote, UnitError>,
        stored: Vec<String>,
        key: &str,
    ) -> Result<(), RunError> {
        match wrote {
            Ok(wrote) => {
                for (at, record, target) in wrote {
                    self.ids.insert(at, target);
                    self.written.add(record, target);
                }
            }
            Err(error) => {
                // After a lost connection the rows may be there, and they name the bytes.
                let unsure = matches!(&error, UnitError::Db(error) if !error.stored_nothing());
                if !unsure {
                    let store = Arc::clone(&self.env.store);
                    tokio::task::spawn_blocking(move || media_in::remove(store.as_ref(), &stored))
                        .await
                        .map_err(|error| RunError::State(error.to_string()))?;
                }
                let (name, detail) = match error {
                    UnitError::Lost => return Err(RunError::Lost),
                    UnitError::Gone => (
                        "IMPORT_RESOURCE_GONE",
                        messages::IMPORT_RESOURCE_GONE.to_string(),
                    ),
                    UnitError::Db(error) => (
                        "import_record_not_saved",
                        messages::import_record_not_saved(error),
                    ),
                };
                self.fail(key.to_string(), &catalogue_key(name), detail);
            }
        }
        Ok(())
    }

    /// A media record's bytes into the store, or the message why not.
    async fn arrive(
        &self,
        record: &Record,
    ) -> Result<Result<Arrived, (&'static str, String)>, RunError> {
        let store = Arc::clone(&self.env.store);
        let validation = self.env.validation.clone();
        if let Some(file) = record.files.first() {
            let shown = format!("{}/{}", file.source.0, file.path.as_str());
            let entry = self
                .derived
                .stored
                .index
                .sources
                .iter()
                .find(|source| source.id == file.source)
                .and_then(|source| {
                    source
                        .walk
                        .entries
                        .binary_search_by(|entry| entry.path.cmp(&file.path))
                        .ok()
                        .map(|at| source.walk.entries[at].disk_path())
                });
            let name = Path::new(file.path.as_str())
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            if let Some((stored, size)) = self.staged_file(&file.source, file.path.as_str()) {
                let arrived = tokio::task::spawn_blocking(move || {
                    media_in::arrive_stored(store.as_ref(), &validation, &stored, size, &name)
                })
                .await
                .map_err(|error| RunError::State(error.to_string()))?;
                return Ok(arrived.map_err(|error| error.failure(&shown)));
            }
            let located = match (self.dirs.get(&file.source), entry) {
                (Some(dir), Some(disk)) => dir.locate(&disk).map_err(|error| error.to_string()),
                _ => Err("the source folder is not available".to_string()),
            };
            let path = match located {
                Ok(path) => path,
                Err(reason) => {
                    return Ok(Err((
                        "import_file_unreadable",
                        messages::import_file_unreadable(&shown, reason),
                    )));
                }
            };
            let arrived = tokio::task::spawn_blocking(move || {
                media_in::arrive_file(store.as_ref(), &validation, &path, &name)
            })
            .await
            .map_err(|error| RunError::State(error.to_string()))?;
            return Ok(arrived.map_err(|error| error.failure(&shown)));
        }
        let (Some(ingester), Some(source)) = (
            record.resolved.ingester.clone(),
            record.resolved.media_source.clone(),
        ) else {
            return Ok(Err((
                "IMPORT_MEDIA_NO_SOURCE",
                messages::IMPORT_MEDIA_NO_SOURCE.to_string(),
            )));
        };
        let http = self.env.http.clone();
        let shown = source.clone();
        let arrived = tokio::task::spawn_blocking(move || {
            media_in::arrive_url(store.as_ref(), &validation, &http, &ingester, &source)
        })
        .await
        .map_err(|error| RunError::State(error.to_string()))?;
        Ok(arrived.map_err(|error| match error {
            ArrivalError::Store(reason) => (
                "import_file_not_stored",
                messages::import_file_not_stored(&shown, reason),
            ),
            ArrivalError::Refused(reason) | ArrivalError::Unreadable(reason) => (
                "import_source_refused",
                messages::import_source_refused(&shown, reason),
            ),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_failure_names_a_registered_message() {
        for name in FAILURE_MESSAGES {
            let registered = messages::REGISTRY
                .iter()
                .find(|message| message.name.eq_ignore_ascii_case(name))
                .unwrap_or_else(|| panic!("{name} is not registered"));
            assert_eq!(catalogue_key(name), registered.key());
        }
    }
}
