//! `item_site`: the item-to-site membership.
//!
//! Upstream's `Entity/Item.php` owns the collection and the database's unique key covers
//! `(item_id, site_id)`, so attaching an item twice keeps one row. The migrator writes the rows it
//! read and reads them back. A site's membership changes in batches: `UpdateSiteItems` chunks item
//! ids at 1000 per statement, and [`ItemSiteRepo::attach`] and [`ItemSiteRepo::detach`] do the
//! same inside one transaction, so a change to 50 000 items is 50 statements and one commit.

use std::collections::{BTreeSet, HashMap};

use sqlx::{ColumnIndex, Decode, Encode, Executor, IntoArguments, Pool, Sqlite, Type};

use super::import_writes::ImportWrites;
use super::rewrites::lock_resources;
use super::run_again::Runs;
use super::{Statement, bind_id, new_id};
use crate::DbError;
use crate::backend::Backend;
use crate::ids::{ItemId, ResourceId, SiteId};
use crate::rows::{HistoryStamp, ItemSiteRow};
use crate::time;

/// Item ids per statement (`UpdateSiteItems::updateSiteItems` chunks at 1000).
const CHUNK: usize = 1000;

/// `item_site` rows.
pub struct ItemSiteRepo<'a, DB: Backend = Sqlite> {
    pool: &'a Pool<DB>,
}

impl<'a, DB: Backend> ItemSiteRepo<'a, DB>
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    for<'q> DB::Arguments<'q>: IntoArguments<'q, DB>,
    usize: ColumnIndex<DB::Row>,
    for<'x> i64: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> &'x str: Encode<'x, DB> + Type<DB> + ColumnIndex<DB::Row>,
{
    pub fn new(pool: &'a Pool<DB>) -> Self {
        Self { pool }
    }

    /// Attach an item to a site. Attaching twice is a no-op.
    pub async fn create(&self, row: &ItemSiteRow) -> Result<(), DbError> {
        self.attach(row.site_id, &[row.item_id]).await
    }

    /// Every membership, ordered by item then site.
    pub async fn list(&self) -> Result<Vec<ItemSiteRow>, DbError> {
        let rows = sqlx::query("SELECT item_id, site_id FROM item_site ORDER BY item_id, site_id")
            .fetch_all(self.pool)
            .await?;
        rows.iter().map(ItemSiteRow::from_db_row::<DB>).collect()
    }

    /// The ids of the items attached to a site, ascending.
    pub async fn site_items(&self, site: SiteId) -> Result<Vec<ItemId>, DbError> {
        let ids: Vec<i64> = sqlx::query_scalar::<DB, i64>(
            "SELECT item_id FROM item_site WHERE site_id = ? ORDER BY item_id",
        )
        .bind(bind_id(site))
        .fetch_all(self.pool)
        .await?;
        ids.into_iter()
            .map(|raw| Ok(ItemId::from(new_id(raw)?)))
            .collect()
    }

    /// Attach items to a site in one transaction. An item already attached keeps its one row.
    pub async fn attach(&self, site: SiteId, items: &[ItemId]) -> Result<(), DbError> {
        let mut tx = self.pool.begin().await?;
        attach_rows::<DB>(&mut tx, site, items).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Detach items from a site in one transaction. An item that is not attached is skipped.
    pub async fn detach(&self, site: SiteId, items: &[ItemId]) -> Result<(), DbError> {
        let mut tx = self.pool.begin().await?;
        detach_rows::<DB>(&mut tx, site, items).await?;
        tx.commit().await?;
        Ok(())
    }
}

impl<DB: Backend> ItemSiteRepo<'_, DB>
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    for<'q> DB::Arguments<'q>: IntoArguments<'q, DB>,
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
    /// Detach and attach items in one transaction, record each item's history entry under `stamp`,
    /// and move its `modified` to now: a person changed which items a site has. An import undo
    /// keeps an item whose `modified` moved after the import wrote it.
    pub async fn change(
        &self,
        site: SiteId,
        attach: &[ItemId],
        detach: &[ItemId],
        stamp: &HistoryStamp,
    ) -> Result<(), DbError> {
        let mut runs = Runs::default();
        loop {
            match self.change_once(site, attach, detach, stamp).await {
                Err(error) => runs.again(error).await?,
                done => return done,
            }
        }
    }

    async fn change_once(
        &self,
        site: SiteId,
        attach: &[ItemId],
        detach: &[ItemId],
        stamp: &HistoryStamp,
    ) -> Result<(), DbError> {
        let touched: Vec<ItemId> = detach.iter().chain(attach).copied().collect();
        // By id, so two changes take their row locks in one order.
        let records: BTreeSet<ResourceId> = touched.iter().map(|item| item.as_resource()).collect();
        let mut tx = self.pool.begin_with(DB::begin_write()).await?;
        lock_resources::<DB>(&mut tx, records.iter()).await?;
        // The history needs only the sites. Whole items would be read while every other save waits.
        let mut before = sites_of::<DB>(&mut tx, &touched).await?;
        detach_rows::<DB>(&mut tx, site, detach).await?;
        attach_rows::<DB>(&mut tx, site, attach).await?;
        let mut after = sites_of::<DB>(&mut tx, &touched).await?;
        let mut writes = ImportWrites::<DB>::new(&mut tx);
        for &item in &touched {
            let old = before.remove(&item).unwrap_or_default();
            let new = after.remove(&item).unwrap_or_default();
            writes.record_sites(item, old, new, stamp).await?;
        }
        touch_rows::<DB>(&mut tx, &touched).await?;
        tx.commit().await?;
        Ok(())
    }
}

/// The sites of each item that is on one, ascending.
async fn sites_of<DB: Backend>(
    conn: &mut DB::Connection,
    items: &[ItemId],
) -> Result<HashMap<ItemId, Vec<SiteId>>, DbError>
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    for<'q> DB::Arguments<'q>: IntoArguments<'q, DB>,
    usize: ColumnIndex<DB::Row>,
    for<'x> i64: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> &'x str: Encode<'x, DB> + Type<DB> + ColumnIndex<DB::Row>,
{
    let mut sites: HashMap<ItemId, Vec<SiteId>> = HashMap::new();
    for chunk in items.chunks(CHUNK) {
        let mut statement =
            Statement::<DB>::new("SELECT item_id, site_id FROM item_site WHERE item_id IN (");
        for (at, item) in chunk.iter().enumerate() {
            if at > 0 {
                statement.push(", ");
            }
            statement.bind(bind_id(*item))?;
        }
        statement.push(") ORDER BY item_id, site_id");
        let (sql, arguments) = statement.into_parts();
        let rows = sqlx::query_with::<DB, _>(&sql, arguments)
            .fetch_all(&mut *conn)
            .await?;
        for row in &rows {
            let row = ItemSiteRow::from_db_row::<DB>(row)?;
            sites.entry(row.item_id).or_default().push(row.site_id);
        }
    }
    Ok(sites)
}

/// Move the `modified` of each item to now. The caller holds the row locks, so a statement for many
/// rows waits for no other write.
async fn touch_rows<DB: Backend>(conn: &mut DB::Connection, items: &[ItemId]) -> Result<(), DbError>
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    for<'q> DB::Arguments<'q>: IntoArguments<'q, DB>,
    for<'x> i64: Encode<'x, DB> + Type<DB>,
    for<'x> String: Encode<'x, DB> + Type<DB>,
{
    let now = time::format(time::now());
    for chunk in items.chunks(CHUNK) {
        let mut statement = Statement::<DB>::new("UPDATE resource SET modified = ");
        statement.bind(now.clone())?;
        statement.push(" WHERE id IN (");
        for (at, item) in chunk.iter().enumerate() {
            if at > 0 {
                statement.push(", ");
            }
            statement.bind(bind_id(*item))?;
        }
        statement.push(")");
        let (sql, arguments) = statement.into_parts();
        sqlx::query_with::<DB, _>(&sql, arguments)
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}

async fn attach_rows<DB: Backend>(
    conn: &mut DB::Connection,
    site: SiteId,
    items: &[ItemId],
) -> Result<(), DbError>
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    for<'q> DB::Arguments<'q>: IntoArguments<'q, DB>,
    for<'x> i64: Encode<'x, DB> + Type<DB>,
{
    for chunk in items.chunks(CHUNK) {
        let mut statement = Statement::<DB>::new(DB::insert_item_site());
        for (at, item) in chunk.iter().enumerate() {
            statement.push(if at == 0 { "(" } else { ", (" });
            statement.bind(bind_id(*item))?;
            statement.push(", ");
            statement.bind(bind_id(site))?;
            statement.push(")");
        }
        let (sql, arguments) = statement.into_parts();
        sqlx::query_with::<DB, _>(&sql, arguments)
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}

async fn detach_rows<DB: Backend>(
    conn: &mut DB::Connection,
    site: SiteId,
    items: &[ItemId],
) -> Result<(), DbError>
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    for<'q> DB::Arguments<'q>: IntoArguments<'q, DB>,
    for<'x> i64: Encode<'x, DB> + Type<DB>,
{
    for chunk in items.chunks(CHUNK) {
        let mut statement = Statement::<DB>::new("DELETE FROM item_site WHERE site_id = ");
        statement.bind(bind_id(site))?;
        statement.push(" AND item_id IN (");
        for (at, item) in chunk.iter().enumerate() {
            if at > 0 {
                statement.push(", ");
            }
            statement.bind(bind_id(*item))?;
        }
        statement.push(")");
        let (sql, arguments) = statement.into_parts();
        sqlx::query_with::<DB, _>(&sql, arguments)
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}
