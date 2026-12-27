//! One item create or update from the API, in one transaction with its history entry.
//!
//! The api layer resolves and checks everything the body names first, then hands the whole write
//! here: the item row, its values, the item sets and sites it joins and leaves, and the media of a
//! new item. The transaction
//! locks the item, reads its image, writes, and records what changed
//! ([`ImportWrites::record_history`]), so a failure keeps the stored item and makes no entry.

use sqlx::{ColumnIndex, Decode, Encode, Executor, IntoArguments, Type};

use super::import_writes::ImportWrites;
use super::record_saves::insert_whole;
use super::request_keys::remember;
use super::resources::{SitePool, selects, touch_modified, update_resource_columns};
use super::revisions::count_save;
use super::run_again::{CHANGED, Runs};
use super::values::replace_values;
use super::{ItemRepo, bind_id, bind_opt_id};
use crate::DbError;
use crate::backend::Backend;
use crate::ids::{ItemId, ItemSetId, SiteId};
use crate::rows::{
    AsRead, BeforeImage, Counted, HistoryStamp, ImageMemberships, ImageValue, ImportResource,
    ItemRow, NewItem, NewWholeMedia, RequestKey, ResourceRow, Revision, Saver, ValueTree,
};

/// The row half of a save.
#[derive(Debug, Clone, Copy)]
pub enum ItemWrite<'a> {
    Create {
        new: &'a NewItem,
        /// Its media, in order. Their `item_id` is ignored.
        media: &'a [NewWholeMedia],
        /// The sites it joins when their pool selects it.
        pools: &'a [SitePool],
        /// One that made a record already is [`DbError::Repeated`].
        key: Option<&'a RequestKey>,
    },
    Update {
        /// What the update was decided from.
        read: &'a AsRead<ItemRow>,
        /// That row with the body's columns applied.
        row: &'a ItemRow,
    },
}

/// The links one save adds and drops. Adding a link the item has, or dropping one it lacks, is a
/// no-op.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Membership<T> {
    pub add: Vec<T>,
    pub drop: Vec<T>,
}

impl<T> Default for Membership<T> {
    fn default() -> Self {
        Self {
            add: Vec::new(),
            drop: Vec::new(),
        }
    }
}

/// One item create or update.
#[derive(Debug, Clone)]
pub struct ItemSave<'a> {
    pub write: ItemWrite<'a>,
    /// The item's values after the save; `None` keeps the stored ones.
    pub values: Option<&'a [ValueTree]>,
    pub item_sets: Membership<ItemSetId>,
    pub sites: Membership<SiteId>,
    pub stamp: HistoryStamp,
    /// The state that an update by the person of `stamp` replaces, `None` for whatever is stored.
    pub replaces: Option<Revision>,
}

/// Whether an item is still what an update read.
fn is_as_read(read: &AsRead<ItemRow>, now: &ResourceRow, before: &BeforeImage) -> bool {
    let ImageMemberships::Item { primary_media, .. } = &before.memberships else {
        return false;
    };
    *now == read.row.resource
        && *primary_media == read.row.primary_media_id
        && read
            .values
            .as_ref()
            .is_none_or(|values| *values == before.values)
}

impl<DB: Backend> ItemRepo<'_, DB>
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
    /// Write one item and record its history entry. Answers the row as written, or `None` when
    /// the item to update is gone. An item that changed since the update read it is
    /// [`DbError::Conflict`], one that is not what the save replaces is [`DbError::Stale`], and
    /// nothing is stored.
    pub async fn save(&self, save: &ItemSave<'_>) -> Result<Option<ItemRow>, DbError> {
        let mut runs = Runs::default();
        loop {
            match self.save_once(save).await {
                Err(error) => runs.again(error).await?,
                done => return done,
            }
        }
    }

    async fn save_once(&self, save: &ItemSave<'_>) -> Result<Option<ItemRow>, DbError> {
        let mut tx = self.pool.begin_with(DB::begin_write()).await?;
        let (row, before) = match save.write {
            ItemWrite::Create { new, key, .. } => {
                let row = Self::insert_item(&mut tx, new).await?;
                remember::<DB>(&mut tx, key, row.resource.id).await?;
                (row, None)
            }
            ItemWrite::Update { read, row } => {
                let mut stored = ImportWrites::<DB>::new(&mut tx);
                // The first statement takes the lock.
                let now = stored.resource_row(row.resource.id).await?;
                let before = stored.before_image(ImportResource::Item(row.id())).await?;
                let (Some(now), Some(before)) = (now, before) else {
                    tx.rollback().await?;
                    return Ok(None);
                };
                let saver = Saver {
                    user: save.stamp.user,
                    replaces: save.replaces,
                };
                let record = Counted::Resource(now.id);
                count_save::<DB>(&mut tx, record, now.modified, saver).await?;
                if !is_as_read(read, &now, &before) {
                    tx.rollback().await?;
                    return Err(CHANGED);
                }
                update_resource_columns(&mut tx, &row.resource).await?;
                sqlx::query("UPDATE item SET primary_media_id = ? WHERE id = ?")
                    .bind(bind_opt_id(row.primary_media_id))
                    .bind(bind_id(row.id()))
                    .execute(&mut *tx)
                    .await?;
                (row.clone(), Some(before))
            }
        };
        let item = row.id();
        if let Some(values) = save.values {
            replace_values::<DB>(&mut tx, row.resource.id, values).await?;
        }
        for set in &save.item_sets.drop {
            sqlx::query("DELETE FROM item_item_set WHERE item_id = ? AND item_set_id = ?")
                .bind(bind_id(item))
                .bind(bind_id(*set))
                .execute(&mut *tx)
                .await?;
        }
        for set in &save.item_sets.add {
            sqlx::query(DB::insert_item_item_set())
                .bind(bind_id(item))
                .bind(bind_id(*set))
                .execute(&mut *tx)
                .await?;
        }
        for site in &save.sites.drop {
            sqlx::query("DELETE FROM item_site WHERE item_id = ? AND site_id = ?")
                .bind(bind_id(item))
                .bind(bind_id(*site))
                .execute(&mut *tx)
                .await?;
        }
        let mut joins = save.sites.add.clone();
        if let ItemWrite::Create { media, pools, .. } = save.write {
            for new in media {
                insert_whole::<DB>(&mut tx, item, new).await?;
            }
            for pool in pools {
                if selects::<DB>(&mut tx, pool, item).await? {
                    joins.push(pool.site);
                }
            }
        }
        let insert_site = format!("{}(?, ?)", DB::insert_item_site());
        for site in &joins {
            sqlx::query(sqlx::AssertSqlSafe(insert_site.as_str()))
                .bind(bind_id(item))
                .bind(bind_id(*site))
                .execute(&mut *tx)
                .await?;
        }
        ImportWrites::<DB>::new(&mut tx)
            .record_history(item, before.as_ref(), &save.stamp)
            .await?;
        ImportWrites::<DB>::new(&mut tx).index_item(item).await?;
        tx.commit().await?;
        Ok(Some(row))
    }

    /// Give one item the values `decide` answers from its image now, and record the history
    /// entry. A value and a note that stay as they are keep their rows. False when the item is
    /// gone.
    pub async fn save_values(
        &self,
        item: ItemId,
        stamp: &HistoryStamp,
        decide: impl Fn(&BeforeImage) -> Vec<ImageValue>,
    ) -> Result<bool, DbError> {
        let mut runs = Runs::default();
        loop {
            match self.save_values_once(item, stamp, &decide).await {
                Err(error) => runs.again(error).await?,
                done => return done,
            }
        }
    }

    async fn save_values_once(
        &self,
        item: ItemId,
        stamp: &HistoryStamp,
        decide: impl Fn(&BeforeImage) -> Vec<ImageValue>,
    ) -> Result<bool, DbError> {
        let mut tx = self.pool.begin_with(DB::begin_write()).await?;
        let target = ImportResource::Item(item);
        let mut writes = ImportWrites::<DB>::new(&mut tx);
        let Some(before) = writes.before_image(target).await? else {
            tx.rollback().await?;
            return Ok(false);
        };
        let values = decide(&before);
        writes.restore_values(target.id(), &values).await?;
        touch_modified::<DB>(writes.conn, &[target.id()]).await?;
        writes.settle(target).await?;
        writes.record_history(item, Some(&before), stamp).await?;
        tx.commit().await?;
        Ok(true)
    }
}
