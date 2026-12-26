//! The links between a record that comes out of the trash and the other records: its own values
//! that name one of them, and their values that name it ([`TrashImage::links`]).
//!
//! A link goes back when both its ends are there, under its own id and with its annotation. The
//! undo of a run puts the records back one at a time, and an end can still be in the trash of this
//! run or of another one. So the target of a record that waits for an end keeps the note
//! [`FailReason::LinksAway`], and each undo ends with a look at those targets
//! ([`BulkRepo::put_links_back`]). What is still to do is read from the snapshot and the note,
//! never remembered: a job that is killed between the records and their links leaves both.
//!
//! A link stays out when the record that holds it was edited since: the edit decided its values.

use std::collections::{BTreeMap, BTreeSet};

use chrono::NaiveDateTime;
use serde_json::Value;
use sqlx::{ColumnIndex, Decode, Encode, Executor, IntoArguments, Type};

use super::item_history::{images_before, record_each};
use super::relations::push_ids;
use super::rewrites::lock_resources;
use super::run_again::Runs;
use super::trash_rows::TrashRows;
use super::{BulkRepo, ImportWrites, Statement, bind_id};
use crate::DbError;
use crate::backend::Backend;
use crate::ids::{BulkId, ItemId, ItemSetId, MediaId, ResourceId};
use crate::rows::trash::{TrashLink, VALUE, int};
use crate::rows::{
    BulkPhase, FailReason, HistoryStamp, ImportResource, TargetState, TrashImage, resource_type,
};

/// How many links one transaction puts on other records: each of those is read, gains a history
/// entry and a search row under the write lock.
pub(super) const LINKS_PER_TURN: usize = 25;

/// How many ids one statement names.
const IDS_PER_STATEMENT: usize = 500;

/// The notes a restored target can hold, the first that holds is the one it keeps. The first is
/// the only one that a later undo can change.
const NOTES: [FailReason; 4] = [
    FailReason::LinksAway,
    FailReason::LinksLeft,
    FailReason::LinksEdited,
    FailReason::LinksFieldGone,
];

/// Where each of some links stands. A link that is in place is in neither list.
#[derive(Default)]
pub(super) struct Weighed<'i> {
    /// Both ends are there, and the link is not.
    pub(super) ready: Vec<TrashLink<'i>>,
    pub(super) left: Vec<(TrashLink<'i>, FailReason)>,
}

impl Weighed<'_> {
    /// What the record's target says of the links that stay out.
    pub(super) fn note(&self) -> Option<FailReason> {
        NOTES
            .into_iter()
            .find(|note| self.left.iter().any(|(_, reason)| reason == note))
    }
}

/// The records that hold `links`: a link on an annotation counts for the record it is about.
pub(super) fn holders(links: &[TrashLink<'_>]) -> Vec<ResourceId> {
    let holders: BTreeSet<u64> = links.iter().map(|link| link.holder).collect();
    holders.into_iter().map(ResourceId).collect()
}

/// Lock both ends of each link and the records `also` names, before the first plain read. The
/// items of the media among the holders too, whose search rows hold the text of their media.
pub(super) async fn lock_ends<DB: Backend>(
    conn: &mut DB::Connection,
    links: &[TrashLink<'_>],
    also: &[ResourceId],
) -> Result<(), DbError>
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: IntoArguments<DB>,
    usize: ColumnIndex<DB::Row>,
    for<'x> i64: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
{
    if DB::for_update().is_empty() {
        return Ok(());
    }
    let mut ends: BTreeSet<ResourceId> = also.iter().copied().collect();
    for link in links {
        ends.extend([link.on, link.to, link.holder].map(ResourceId));
    }
    let holders = holders(links);
    if !holders.is_empty() {
        let mut statement = Statement::<DB>::new("SELECT item_id FROM media WHERE id IN (");
        push_ids(&mut statement, &holders)?;
        statement.push(")");
        statement.push(DB::for_update());
        let (sql, arguments) = statement.into_parts();
        let items: Vec<i64> = sqlx::query_scalar_with::<DB, i64, _>(sql, arguments)
            .fetch_all(&mut *conn)
            .await?;
        ends.extend(
            items
                .into_iter()
                .filter_map(|id| u64::try_from(id).ok())
                .map(ResourceId),
        );
    }
    lock_resources::<DB>(conn, ends.iter()).await
}

impl<DB: Backend> TrashRows<'_, DB>
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: IntoArguments<DB>,
    usize: ColumnIndex<DB::Row>,
    for<'x> i64: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> Option<i64>: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> bool: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> String: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> Option<String>: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> &'x str: Encode<'x, DB> + Type<DB> + ColumnIndex<DB::Row>,
{
    /// Where each of `links` stands now.
    pub(super) async fn weigh<'i>(
        &mut self,
        links: &[TrashLink<'i>],
    ) -> Result<Weighed<'i>, DbError> {
        let of = |read: fn(&TrashLink<'i>) -> u64| links.iter().map(read).collect::<BTreeSet<_>>();
        let ids: Vec<u64> = of(|link| link.id).into_iter().collect();
        let stored: BTreeMap<u64, (Option<u64>, Option<u64>)> = self
            .select(&VALUE, "id", &ids)
            .await?
            .iter()
            .filter_map(|row| {
                let ends = (int(row, "resource_id"), int(row, "value_resource_id"));
                Some((int(row, "id")?, ends))
            })
            .collect();
        let fields = self
            .existing("property", "id", &of(|link| link.property))
            .await?;
        let mut ends = of(|link| link.on);
        ends.extend(of(|link| link.to));
        let here = self.existing("resource", "id", &ends).await?;
        let modified = self.modified(&of(|link| link.holder)).await?;
        let mut weighed = Weighed::default();
        for link in links {
            let taken = stored.get(&link.id);
            if taken == Some(&(Some(link.on), Some(link.to))) {
                continue;
            }
            let edited = match modified.get(&link.holder) {
                Some(now) => *now != link.modified || taken.is_some(),
                None => false,
            };
            let reason = if !fields.contains(&link.property) {
                FailReason::LinksFieldGone
            } else if edited && link.incoming {
                FailReason::LinksLeft
            } else if edited {
                FailReason::LinksEdited
            } else if !modified.contains_key(&link.holder)
                || !here.contains(&link.on)
                || !here.contains(&link.to)
            {
                FailReason::LinksAway
            } else {
                weighed.ready.push(*link);
                continue;
            };
            weighed.left.push((*link, reason));
        }
        Ok(weighed)
    }

    /// Insert the values of `links`, each with its annotation unless another value took that.
    pub(super) async fn put_links(&mut self, links: &[TrashLink<'_>]) -> Result<(), DbError> {
        for link in links {
            let mut value = link.value.clone();
            if let Some(annotation) = int(&value, "value_annotation_id") {
                let one = BTreeSet::from([annotation]);
                let free = !self
                    .existing("value_annotation", "id", &one)
                    .await?
                    .is_empty()
                    && self
                        .existing("value", "value_annotation_id", &one)
                        .await?
                        .is_empty();
                if !free {
                    value.insert("value_annotation_id".to_string(), Value::Null);
                }
            }
            self.insert(&VALUE, &value).await?;
        }
        Ok(())
    }

    /// Each of `resources` that is there, with its `modified`.
    pub(super) async fn modified(
        &mut self,
        resources: &BTreeSet<u64>,
    ) -> Result<BTreeMap<u64, Option<NaiveDateTime>>, DbError> {
        let ids: Vec<ResourceId> = resources.iter().copied().map(ResourceId).collect();
        let mut found = BTreeMap::new();
        for chunk in ids.chunks(IDS_PER_STATEMENT) {
            let mut statement =
                Statement::<DB>::new("SELECT id, modified FROM resource WHERE id IN (");
            push_ids(&mut statement, chunk)?;
            statement.push(")");
            let (sql, arguments) = statement.into_parts();
            let rows = sqlx::query_with::<DB, _>(sql, arguments)
                .fetch_all(&mut *self.conn)
                .await?;
            for row in &rows {
                found.insert(DB::id(row, "id")?, DB::opt_datetime(row, "modified")?);
            }
        }
        Ok(found)
    }
}

/// Write the search rows of `records` again, and of the items of the media among them, each once:
/// an item's row holds the text of all its media, and every row the titles of the linked records.
pub(super) async fn index_records<DB: Backend>(
    writes: &mut ImportWrites<'_, DB>,
    records: &BTreeSet<ResourceId>,
) -> Result<(), DbError>
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: IntoArguments<DB>,
    usize: ColumnIndex<DB::Row>,
    for<'x> i64: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> Option<i64>: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> bool: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> String: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> Option<String>: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> Vec<u8>: Decode<'x, DB> + Type<DB>,
    for<'x> Option<Vec<u8>>: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> &'x str: Encode<'x, DB> + Type<DB> + ColumnIndex<DB::Row>,
    for<'x> f64: Decode<'x, DB> + Type<DB>,
{
    let records: Vec<ResourceId> = records.iter().copied().collect();
    let mut items = BTreeSet::new();
    for chunk in records.chunks(IDS_PER_STATEMENT) {
        let mut statement =
            Statement::<DB>::new("SELECT id, resource_type FROM resource WHERE id IN (");
        push_ids(&mut statement, chunk)?;
        statement.push(") ORDER BY id");
        let (sql, arguments) = statement.into_parts();
        let rows = sqlx::query_with::<DB, _>(sql, arguments)
            .fetch_all(&mut *writes.conn)
            .await?;
        for row in &rows {
            let id: u64 = DB::id(row, "id")?;
            let target = match DB::text(row, "resource_type")?.as_str() {
                resource_type::ITEM => {
                    items.insert(ItemId(id));
                    continue;
                }
                resource_type::ITEM_SET => ImportResource::ItemSet(ItemSetId(id)),
                resource_type::MEDIA => ImportResource::Media(MediaId(id)),
                _ => continue,
            };
            items.extend(writes.index_row(target).await?);
        }
    }
    for item in items {
        writes.index_item(item).await?;
    }
    Ok(())
}

/// What one transaction of [`BulkRepo::put_links_back`] did.
enum Turn {
    Put,
    /// The undo no longer works, or the target is not restored: another worker has it.
    Lost,
}

impl<DB: Backend> BulkRepo<'_, DB>
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: IntoArguments<DB>,
    usize: ColumnIndex<DB::Row>,
    for<'x> i64: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> Option<i64>: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> bool: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> String: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> Option<String>: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> Vec<u8>: Decode<'x, DB> + Type<DB>,
    for<'x> Option<Vec<u8>>: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> &'x str: Encode<'x, DB> + Type<DB> + ColumnIndex<DB::Row>,
    for<'x> f64: Decode<'x, DB> + Type<DB>,
{
    /// The records of delete run `id` that are back in place.
    pub async fn restored(&self, id: BulkId) -> Result<Vec<(BulkId, ItemId)>, DbError> {
        let rows = sqlx::query(
            "SELECT bulk_id, item_id FROM romeka_bulk_target
             WHERE bulk_id = ? AND state = 'restored' ORDER BY item_id",
        )
        .bind(bind_id(id))
        .fetch_all(self.pool)
        .await?;
        rows.iter()
            .map(|row| Ok((DB::id(row, "bulk_id")?, DB::id(row, "item_id")?)))
            .collect()
    }

    /// The restored records of every delete run whose links wait for a record that was not there.
    pub async fn waiting_for_links(&self) -> Result<Vec<(BulkId, ItemId)>, DbError> {
        let rows = sqlx::query(
            "SELECT t.bulk_id, t.item_id FROM romeka_bulk b
             JOIN romeka_bulk_target t ON t.bulk_id = b.id
             WHERE b.kind = 'delete' AND t.state = 'restored' AND t.error = ?
             ORDER BY t.bulk_id, t.item_id",
        )
        .bind(FailReason::LinksAway.as_str())
        .fetch_all(self.pool)
        .await?;
        rows.iter()
            .map(|row| Ok((DB::id(row, "bulk_id")?, DB::id(row, "item_id")?)))
            .collect()
    }

    /// Put back the links of the restored record `target`, of any delete run, whose two ends are
    /// there now, as the undo of run `id`; then say in its note why the others stay out. A record
    /// with no note keeps none: a link it lacks may be one that an edit took since. Each item that
    /// gains a link gains a history entry under `stamp`.
    pub async fn put_links_back(
        &self,
        id: BulkId,
        target: (BulkId, ItemId),
        stamp: &HistoryStamp,
    ) -> Result<(), DbError> {
        let row = sqlx::query(
            "SELECT image, error FROM romeka_bulk_target
             WHERE bulk_id = ? AND item_id = ? AND state = 'restored'",
        )
        .bind(bind_id(target.0))
        .bind(bind_id(target.1))
        .fetch_optional(self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(());
        };
        let Some(image) = DB::opt_json(&row, "image")? else {
            return Ok(());
        };
        let had = DB::opt_text(&row, "error")?;
        let image = TrashImage::from_json(&image)?;
        let links = image.links()?;
        if links.is_empty() {
            return Ok(());
        }
        // Weighed with no lock, so a record whose links still wait costs no write.
        let left = loop {
            let mut conn = self.pool.acquire().await?;
            let mut rows = TrashRows::<DB> { conn: &mut *conn };
            let weighed = rows.weigh(&links).await?;
            drop(conn);
            if weighed.ready.is_empty() {
                break weighed.note();
            }
            for turn in weighed.ready.chunks(LINKS_PER_TURN) {
                let mut runs = Runs::default();
                loop {
                    match self.link_turn(id, target, turn, stamp).await {
                        Ok(Turn::Put) => break,
                        Ok(Turn::Lost) => return Ok(()),
                        Err(error) => runs.again(error).await?,
                    }
                }
            }
        };
        let note = left.map(FailReason::as_str);
        if let Some(had) = had.filter(|had| Some(had.as_str()) != note) {
            sqlx::query(
                "UPDATE romeka_bulk_target SET error = ?
                 WHERE bulk_id = ? AND item_id = ? AND state = 'restored' AND error = ?",
            )
            .bind(note.map(str::to_string))
            .bind(bind_id(target.0))
            .bind(bind_id(target.1))
            .bind(had)
            .execute(self.pool)
            .await?;
        }
        Ok(())
    }

    async fn link_turn(
        &self,
        id: BulkId,
        target: (BulkId, ItemId),
        links: &[TrashLink<'_>],
        stamp: &HistoryStamp,
    ) -> Result<Turn, DbError> {
        let mut tx = self.pool.begin_with(DB::begin_write()).await?;
        let [undoing, stopping] = BulkPhase::Undo.live().map(|status| status.as_str());
        let run = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT id FROM romeka_bulk WHERE id = ? AND status IN (?, ?){}",
            DB::for_update()
        )))
        .bind(bind_id(id))
        .bind(undoing)
        .bind(stopping)
        .fetch_optional(&mut *tx)
        .await?;
        let restored = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT item_id FROM romeka_bulk_target
             WHERE bulk_id = ? AND item_id = ? AND state = ?{}",
            DB::for_update()
        )))
        .bind(bind_id(target.0))
        .bind(bind_id(target.1))
        .bind(TargetState::Restored.as_str())
        .fetch_optional(&mut *tx)
        .await?;
        if run.is_none() || restored.is_none() {
            tx.rollback().await?;
            return Ok(Turn::Lost);
        }
        lock_ends::<DB>(&mut tx, links, &[]).await?;
        let mut rows = TrashRows::<DB> { conn: &mut *tx };
        let ready = rows.weigh(links).await?.ready;
        let holders = holders(&ready);
        let before = images_before::<DB>(&mut *rows.conn, &holders).await?;
        rows.put_links(&ready).await?;
        record_each::<DB>(&mut *rows.conn, &before, stamp).await?;
        let indexed = holders.into_iter().collect();
        index_records(&mut ImportWrites::<DB>::new(&mut tx), &indexed).await?;
        tx.commit().await?;
        Ok(Turn::Put)
    }
}
