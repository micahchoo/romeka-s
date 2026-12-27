//! One item set or media create or update from the API, in one transaction: the row, its values and
//! its index row.
//!
//! The api layer decides an update from the record as it read it, without a lock. The transaction
//! locks the record and looks whether it is still that one, so an update never undoes a write it did
//! not see. Items have their own, with memberships and history (`item_saves.rs`).

use sqlx::{ColumnIndex, Decode, Encode, Executor, IntoArguments, Type};

use super::import_writes::ImportWrites;
use super::media::{MEDIA_FROM, MEDIA_PROJECTION};
use super::resources::ITEM_SET_COLUMNS;
use super::run_again::{CHANGED, Runs};
use super::values::replace_values;
use super::{ItemSetRepo, MediaRepo, bind_id};
use crate::DbError;
use crate::backend::Backend;
use crate::rows::{AsRead, ImportResource, ItemSetRow, MediaRow, NewItemSet, NewMedia, ValueTree};

macro_rules! save_record {
    ($repo:ident, $kind:ident, $new:ident, $row:ident, $select:expr, $what:literal) => {
        impl<DB: Backend> $repo<'_, DB>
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
            #[doc = concat!("Create one ", $what, " with its values. A failure stores neither.")]
            pub async fn create_whole(
                &self,
                new: &$new,
                values: &[ValueTree],
            ) -> Result<$row, DbError> {
                let mut runs = Runs::default();
                loop {
                    match self.create_once(new, values).await {
                        Err(error) => runs.again(error).await?,
                        done => return done,
                    }
                }
            }

            async fn create_once(
                &self,
                new: &$new,
                values: &[ValueTree],
            ) -> Result<$row, DbError> {
                let mut tx = self.pool.begin_with(DB::begin_write()).await?;
                let row = Self::insert(&mut tx, new).await?;
                replace_values::<DB>(&mut tx, row.resource.id, values).await?;
                let mut index = ImportWrites::<DB>::new(&mut tx);
                index.index_row(ImportResource::$kind(row.id())).await?;
                tx.commit().await?;
                Ok(row)
            }

            #[doc = concat!("Write one ", $what, " and, unless `values` is `None`, its values. False when it is gone.")]
            /// One that changed since the update `read` it is [`DbError::Conflict`], and nothing is
            /// stored.
            pub async fn save(
                &self,
                read: &AsRead<$row>,
                row: &$row,
                values: Option<&[ValueTree]>,
            ) -> Result<bool, DbError> {
                let mut runs = Runs::default();
                loop {
                    match self.save_once(read, row, values).await {
                        Err(error) => runs.again(error).await?,
                        done => return done,
                    }
                }
            }

            async fn save_once(
                &self,
                read: &AsRead<$row>,
                row: &$row,
                values: Option<&[ValueTree]>,
            ) -> Result<bool, DbError> {
                let id = row.resource.id;
                let mut tx = self.pool.begin_with(DB::begin_write()).await?;
                // The lock is on the row every write of a record locks first, and on no other.
                let lock = format!("SELECT id FROM resource WHERE id = ?{}", DB::for_update());
                sqlx::query(sqlx::AssertSqlSafe(lock))
                    .bind(bind_id(id))
                    .fetch_optional(&mut *tx)
                    .await?;
                let select = format!("{} WHERE resource.id = ?", $select);
                let now = sqlx::query(sqlx::AssertSqlSafe(select))
                    .bind(bind_id(id))
                    .fetch_optional(&mut *tx)
                    .await?;
                let Some(now) = now else {
                    tx.rollback().await?;
                    return Ok(false);
                };
                let mut same = $row::from_db_row::<DB>(&now)? == read.row;
                if let Some(values) = &read.values {
                    let mut stored = ImportWrites::<DB>::new(&mut tx);
                    same = same && stored.image_values(id).await? == *values;
                }
                if !same {
                    tx.rollback().await?;
                    return Err(CHANGED);
                }
                Self::write(&mut tx, row).await?;
                if let Some(values) = values {
                    replace_values::<DB>(&mut tx, id, values).await?;
                }
                let mut index = ImportWrites::<DB>::new(&mut tx);
                index.index_row(ImportResource::$kind(row.id())).await?;
                tx.commit().await?;
                Ok(true)
            }
        }
    };
}

save_record!(
    ItemSetRepo,
    ItemSet,
    NewItemSet,
    ItemSetRow,
    ITEM_SET_COLUMNS,
    "item set"
);
save_record!(
    MediaRepo,
    Media,
    NewMedia,
    MediaRow,
    format_args!("{MEDIA_PROJECTION}{MEDIA_FROM}"),
    "media"
);
