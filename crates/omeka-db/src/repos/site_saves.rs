//! One site update from the API, in one transaction: the row, and each list and setting it changes.
//!
//! As for a record (`record_saves.rs`), the api layer decides an update from the site as it read
//! it, without a lock. The transaction locks the site and looks whether it is still that one.

use sqlx::{ColumnIndex, Decode, Encode, Executor, IntoArguments, Type};

use super::revisions::count_save;
use super::run_again::{CHANGED, Runs};
use super::settings::SiteSettingRepo;
use super::{SiteRepo, bind_id};
use crate::DbError;
use crate::backend::Backend;
use crate::ids::{ItemSetId, PageId, UserId};
use crate::rows::{Counted, Saver, SiteRow};

/// What an update of a site writes. `None` keeps what is stored.
#[derive(Debug, Clone, Copy)]
pub struct SiteSave<'a> {
    /// The site that the update was decided from.
    pub read: &'a SiteRow,
    pub row: &'a SiteRow,
    /// The people of the site: everybody else loses their role.
    pub permissions: Option<&'a [(UserId, String)]>,
    /// The item sets of the site, in order.
    pub item_sets: Option<&'a [ItemSetId]>,
    /// The pages that stay.
    pub pages: Option<&'a [PageId]>,
    pub saver: Saver,
    /// Settings by key. `None` removes one.
    pub settings: &'a [(String, Option<serde_json::Value>)],
}

impl<DB: Backend> SiteRepo<'_, DB>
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
    /// Store an update whole, or nothing of it. False when the site is gone. One that changed since
    /// the update read it is [`DbError::Conflict`], and one that is not what the saver replaces is
    /// [`DbError::Stale`].
    pub async fn save(&self, save: &SiteSave<'_>) -> Result<bool, DbError> {
        let mut runs = Runs::default();
        loop {
            match self.save_once(save).await {
                Err(error) => runs.again(error).await?,
                done => return done,
            }
        }
    }

    async fn save_once(&self, save: &SiteSave<'_>) -> Result<bool, DbError> {
        let id = save.row.id;
        let mut tx = self.pool.begin_with(DB::begin_write()).await?;
        let lock = format!("SELECT * FROM site WHERE id = ?{}", DB::for_update());
        let now = sqlx::query(sqlx::AssertSqlSafe(lock))
            .bind(bind_id(id))
            .fetch_optional(&mut *tx)
            .await?;
        let Some(now) = now else {
            tx.rollback().await?;
            return Ok(false);
        };
        let now = SiteRow::from_db_row::<DB>(&now)?;
        count_save::<DB>(&mut tx, Counted::Site(id), now.modified, save.saver).await?;
        if now != *save.read {
            tx.rollback().await?;
            return Err(CHANGED);
        }
        Self::write(&mut tx, save.row).await?;
        if let Some(wanted) = save.permissions {
            Self::put_permissions(&mut tx, id, wanted).await?;
        }
        if let Some(wanted) = save.item_sets {
            Self::put_item_sets(&mut tx, id, wanted).await?;
        }
        if let Some(kept) = save.pages {
            Self::keep_pages(&mut tx, id, kept).await?;
        }
        for (key, value) in save.settings {
            match value {
                Some(value) => SiteSettingRepo::<DB>::set_on(&mut tx, id, key, value).await?,
                None => SiteSettingRepo::<DB>::delete_on(&mut tx, id, key).await?,
            }
        }
        tx.commit().await?;
        Ok(true)
    }
}
