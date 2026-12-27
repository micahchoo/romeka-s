//! `romeka_site_page_version`: a page's saved states, and the save that makes one.
//!
//! [`PageVersionRepo::save`] is the whole of a page save in one serialized transaction: the
//! conflict check, the page row, the block and attachment rewrite, the new version and the
//! retention trim. A failing row rolls back all of it, so a save never leaves a page with only some
//! of its blocks. No statement here updates a version row. A save that the server ended because of
//! another write runs again from the conflict check, so it never overwrites what that write saved.
//!
//! [`PageVersionRepo::create`] is the whole of a page create the same way: the page row, its
//! blocks and attachments, and version 1 with origin `create` and the creating user.
//! [`super::SiteRepo::create_whole`] records its first page's version 1 the same way.
//!
//! Each version holds a state as it went live. A page with no version yet (made before 0007, or
//! by a write that keeps none) has its first save also record the state it replaces, with origin
//! `before_history` and no user, so that content is kept too.

use chrono::NaiveDateTime;
use serde_json::Value;
use sqlx::{ColumnIndex, Decode, Encode, Executor, IntoArguments, Pool, Sqlite, Transaction, Type};

use super::run_again::{CHANGED, Runs};
use super::sites::insert_page;
use super::{Statement, bind_id, bind_opt_id, insert_id, json_text};
use crate::DbError;
use crate::backend::Backend;
use crate::ids::{BlockId, PageId, UserId};
use crate::rows::{
    BlockChange, NewPageBlock, PageCreate, PageImage, PageImageBlock, PageSave, PageSaveOutcome,
    PageVersionOrigin, PageVersionRow, SiteBlockAttachmentRow, SiteBlockRow, SitePageRow,
};
use crate::time;

/// How many versions a page keeps. A save that makes the 101st deletes the oldest.
pub const KEPT_VERSIONS: u32 = 100;

/// Turns a stored page into the snapshot a version keeps. The caller owns the snapshot's shape.
pub type Snapshot<'s> = &'s (dyn Fn(&PageImage) -> Result<Value, DbError> + Send + Sync);

/// A page's versions, and the save that appends one.
pub struct PageVersionRepo<'a, DB: Backend = Sqlite> {
    pool: &'a Pool<DB>,
}

impl<'a, DB: Backend> PageVersionRepo<'a, DB>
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
    pub fn new(pool: &'a Pool<DB>) -> Self {
        Self { pool }
    }

    /// Create a page with its blocks and record the state it has as version 1, made by
    /// `create.user`. A failing row rolls back all of it, so a create leaves a whole page or none.
    pub async fn create(
        &self,
        create: &PageCreate<'_>,
        snapshot: Snapshot<'_>,
    ) -> Result<SitePageRow, DbError> {
        let mut runs = Runs::default();
        loop {
            match self.create_once(create, snapshot).await {
                Err(error) => runs.again(error).await?,
                done => return done,
            }
        }
    }

    async fn create_once(
        &self,
        create: &PageCreate<'_>,
        snapshot: Snapshot<'_>,
    ) -> Result<SitePageRow, DbError> {
        let mut tx = self.pool.begin_with(DB::begin_write()).await?;
        let page = insert_page::<DB>(&mut tx, create.page).await?;
        insert_blocks::<DB>(&mut tx, page.id, create.blocks).await?;
        let page = insert_created_version::<DB>(&mut tx, page, create.user, snapshot).await?;
        tx.commit().await?;
        Ok(page)
    }

    /// Save a page and record the state it now has as its next version.
    pub async fn save(
        &self,
        save: &PageSave<'_>,
        snapshot: Snapshot<'_>,
    ) -> Result<PageSaveOutcome, DbError> {
        let mut runs = Runs::default();
        loop {
            match self.save_once(save, snapshot).await {
                Err(error) => runs.again(error).await?,
                done => return done,
            }
        }
    }

    async fn save_once(
        &self,
        save: &PageSave<'_>,
        snapshot: Snapshot<'_>,
    ) -> Result<PageSaveOutcome, DbError> {
        let mut tx = self.pool.begin_with(DB::begin_write()).await?;
        let Some(current) = page_row::<DB>(&mut tx, save.page.id, DB::for_update()).await? else {
            return Ok(PageSaveOutcome::Missing);
        };
        let last = latest::<DB>(&mut tx, save.page.id).await?;
        let number = last.as_ref().map_or(0, |last| last.number);
        let other_date = save
            .expected_modified
            .is_some_and(|expected| current.modified != Some(expected));
        let other_state = save.replaces.is_some_and(|seen| {
            seen.number != u64::from(number) || seen.modified != current.modified
        });
        if other_date || other_state {
            // A script or Omeka S writes no version: nobody is named rather than the wrong person.
            let dated = current.modified.unwrap_or(current.created);
            return Ok(PageSaveOutcome::Stale {
                modified: current.modified,
                saved_by: last
                    .filter(|last| last.created == dated)
                    .and_then(|last| last.user),
                version: number,
            });
        }
        if save.read.is_some_and(|read| *read != current) {
            return Err(CHANGED);
        }
        let mut version = number;
        if version == 0 {
            let before = image::<DB>(&mut tx, current).await?;
            let created = before.page.modified.unwrap_or(before.page.created);
            version = 1;
            insert_version::<DB>(
                &mut tx,
                save.page.id,
                Version {
                    number: version,
                    created,
                    user: None,
                    origin: PageVersionOrigin::BeforeHistory,
                },
                &snapshot(&before)?,
            )
            .await?;
        }
        let now = time::now();
        write_page::<DB>(&mut tx, save.page, now).await?;
        match save.blocks {
            BlockChange::Keep => {}
            BlockChange::Replace(blocks) => {
                clear_blocks::<DB>(&mut tx, save.page.id).await?;
                insert_blocks::<DB>(&mut tx, save.page.id, blocks).await?;
            }
            BlockChange::Append(blocks) => {
                insert_blocks::<DB>(&mut tx, save.page.id, blocks).await?
            }
        }
        let Some(saved) = page_row::<DB>(&mut tx, save.page.id, "").await? else {
            return Ok(PageSaveOutcome::Missing);
        };
        let after = image::<DB>(&mut tx, saved).await?;
        version += 1;
        insert_version::<DB>(
            &mut tx,
            save.page.id,
            Version {
                number: version,
                created: now,
                user: save.user,
                origin: PageVersionOrigin::Save,
            },
            &snapshot(&after)?,
        )
        .await?;
        sqlx::query("DELETE FROM romeka_site_page_version WHERE page_id = ? AND version <= ?")
            .bind(bind_id(save.page.id))
            .bind(i64::from(version) - i64::from(KEPT_VERSIONS))
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(PageSaveOutcome::Saved {
            page: after.page,
            version,
        })
    }

    /// The number of a page's last version, 0 for a page without one.
    pub async fn last(&self, page: PageId) -> Result<u32, DbError> {
        let last: Option<i64> = sqlx::query_scalar(
            "SELECT MAX(version) FROM romeka_site_page_version WHERE page_id = ?",
        )
        .bind(bind_id(page))
        .fetch_one(self.pool)
        .await?;
        last.map_or(Ok(0), version_number)
    }

    /// Every kept version of a page, newest first.
    pub async fn list(&self, page: PageId) -> Result<Vec<PageVersionRow>, DbError> {
        let rows = sqlx::query(
            "SELECT * FROM romeka_site_page_version WHERE page_id = ? ORDER BY version DESC",
        )
        .bind(bind_id(page))
        .fetch_all(self.pool)
        .await?;
        rows.iter().map(PageVersionRow::from_db_row::<DB>).collect()
    }

    /// One version of a page, `None` when it was never made or no longer kept.
    pub async fn get(&self, page: PageId, version: u32) -> Result<Option<PageVersionRow>, DbError> {
        let row =
            sqlx::query("SELECT * FROM romeka_site_page_version WHERE page_id = ? AND version = ?")
                .bind(bind_id(page))
                .bind(i64::from(version))
                .fetch_optional(self.pool)
                .await?;
        row.as_ref()
            .map(PageVersionRow::from_db_row::<DB>)
            .transpose()
    }
}

async fn page_row<DB: Backend>(
    tx: &mut Transaction<'static, DB>,
    id: PageId,
    lock: &str,
) -> Result<Option<SitePageRow>, DbError>
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: IntoArguments<DB>,
    for<'x> i64: Encode<'x, DB> + Type<DB>,
{
    let sql = format!("SELECT * FROM site_page WHERE id = ?{lock}");
    let row = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(bind_id(id))
        .fetch_optional(&mut **tx)
        .await?;
    row.as_ref().map(SitePageRow::from_db_row::<DB>).transpose()
}

/// What a save needs of a page's last version.
struct Last {
    number: u32,
    user: Option<UserId>,
    created: NaiveDateTime,
}

fn version_number(raw: i64) -> Result<u32, DbError> {
    u32::try_from(raw).map_err(|_| DbError::Column {
        column: "version",
        reason: format!("not a version number: {raw}"),
    })
}

/// The last version, `None` before the first save.
///
/// It locks the row although the page is locked: a plain read here would be the first of the save,
/// before its deletes, and MariaDB would then end the save each time another page changed.
async fn latest<DB: Backend>(
    tx: &mut Transaction<'static, DB>,
    page: PageId,
) -> Result<Option<Last>, DbError>
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: IntoArguments<DB>,
    usize: ColumnIndex<DB::Row>,
    for<'x> i64: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> Option<i64>: Decode<'x, DB> + Type<DB>,
{
    let sql = format!(
        "SELECT version, user_id, created FROM romeka_site_page_version WHERE page_id = ?
         ORDER BY version DESC LIMIT 1{}",
        DB::for_update()
    );
    let row = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(bind_id(page))
        .fetch_optional(&mut **tx)
        .await?;
    row.map(|row| {
        Ok(Last {
            number: version_number(DB::int(&row, "version")?)?,
            user: DB::opt_id::<UserId>(&row, "user_id")?,
            created: DB::datetime(&row, "created")?,
        })
    })
    .transpose()
}

async fn image<DB: Backend>(
    tx: &mut Transaction<'static, DB>,
    page: SitePageRow,
) -> Result<PageImage, DbError>
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: IntoArguments<DB>,
    usize: ColumnIndex<DB::Row>,
    for<'x> i64: Encode<'x, DB> + Type<DB>,
    for<'x> &'x str: ColumnIndex<DB::Row>,
{
    let rows = sqlx::query("SELECT * FROM site_page_block WHERE page_id = ? ORDER BY position, id")
        .bind(bind_id(page.id))
        .fetch_all(&mut **tx)
        .await?;
    let mut blocks = Vec::with_capacity(rows.len());
    for row in &rows {
        let block = SiteBlockRow::from_db_row::<DB>(row)?;
        let attachments = sqlx::query(
            "SELECT * FROM site_block_attachment WHERE block_id = ? ORDER BY position, id",
        )
        .bind(bind_id(block.id))
        .fetch_all(&mut **tx)
        .await?
        .iter()
        .map(SiteBlockAttachmentRow::from_db_row::<DB>)
        .collect::<Result<_, _>>()?;
        blocks.push(PageImageBlock { block, attachments });
    }
    Ok(PageImage { page, blocks })
}

/// Record a just-made page, with the blocks and attachments it has in `tx`, as its version 1:
/// origin `create`, by `user`, dated when the page was created. A page create and a site create
/// both call this inside their own transaction, so a page made in Romeka starts with a history.
pub(crate) async fn insert_created_version<DB: Backend>(
    tx: &mut Transaction<'static, DB>,
    page: SitePageRow,
    user: Option<UserId>,
    snapshot: Snapshot<'_>,
) -> Result<SitePageRow, DbError>
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: IntoArguments<DB>,
    usize: ColumnIndex<DB::Row>,
    for<'x> i64: Encode<'x, DB> + Type<DB>,
    for<'x> Option<i64>: Encode<'x, DB> + Type<DB>,
    for<'x> String: Encode<'x, DB> + Type<DB>,
    for<'x> &'x str: Encode<'x, DB> + Type<DB> + ColumnIndex<DB::Row>,
{
    let created = page.created;
    let made = image::<DB>(tx, page).await?;
    insert_version::<DB>(
        tx,
        made.page.id,
        Version {
            number: 1,
            created,
            user,
            origin: PageVersionOrigin::Create,
        },
        &snapshot(&made)?,
    )
    .await?;
    Ok(made.page)
}

/// The columns of one version row beside its page and snapshot.
struct Version {
    number: u32,
    created: NaiveDateTime,
    user: Option<UserId>,
    origin: PageVersionOrigin,
}

async fn insert_version<DB: Backend>(
    tx: &mut Transaction<'static, DB>,
    page: PageId,
    version: Version,
    snapshot: &Value,
) -> Result<(), DbError>
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: IntoArguments<DB>,
    for<'x> i64: Encode<'x, DB> + Type<DB>,
    for<'x> Option<i64>: Encode<'x, DB> + Type<DB>,
    for<'x> String: Encode<'x, DB> + Type<DB>,
    for<'x> &'x str: Encode<'x, DB> + Type<DB>,
{
    sqlx::query(
        "INSERT INTO romeka_site_page_version
             (page_id, version, created, user_id, origin, snapshot)
         VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(bind_id(page))
    .bind(i64::from(version.number))
    .bind(time::format(version.created))
    .bind(bind_opt_id(version.user))
    .bind(version.origin.as_str())
    .bind(json_text(snapshot)?)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Write every page column except `created`, with `modified` at `now`.
async fn write_page<DB: Backend>(
    tx: &mut Transaction<'static, DB>,
    page: &SitePageRow,
    now: NaiveDateTime,
) -> Result<(), DbError>
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: IntoArguments<DB>,
    for<'x> i64: Encode<'x, DB> + Type<DB>,
    for<'x> bool: Encode<'x, DB> + Type<DB>,
    for<'x> String: Encode<'x, DB> + Type<DB>,
    for<'x> Option<String>: Encode<'x, DB> + Type<DB>,
    for<'x> &'x str: Encode<'x, DB> + Type<DB>,
{
    sqlx::query(
        "UPDATE site_page
         SET slug = ?, title = ?, is_public = ?, layout = ?, layout_data = ?, modified = ?
         WHERE id = ?",
    )
    .bind(page.slug.as_str())
    .bind(page.title.as_str())
    .bind(page.is_public)
    .bind(page.layout.clone())
    .bind(page.layout_data.as_ref().map(json_text).transpose()?)
    .bind(time::format(now))
    .bind(bind_id(page.id))
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn clear_blocks<DB: Backend>(
    tx: &mut Transaction<'static, DB>,
    page: PageId,
) -> Result<(), DbError>
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: IntoArguments<DB>,
    for<'x> i64: Encode<'x, DB> + Type<DB>,
{
    sqlx::query(
        "DELETE FROM site_block_attachment WHERE block_id IN (
             SELECT id FROM site_page_block WHERE page_id = ?)",
    )
    .bind(bind_id(page))
    .execute(&mut **tx)
    .await?;
    sqlx::query("DELETE FROM site_page_block WHERE page_id = ?")
        .bind(bind_id(page))
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Attachments one statement inserts.
const ATTACHMENTS_PER_INSERT: usize = 100;

/// Insert blocks at positions 1, 2, ... and their attachments likewise, as
/// `SitePageAdapter::hydrateBlocks` numbers them.
async fn insert_blocks<DB: Backend>(
    tx: &mut Transaction<'static, DB>,
    page: PageId,
    blocks: &[NewPageBlock],
) -> Result<(), DbError>
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: IntoArguments<DB>,
    for<'x> i64: Encode<'x, DB> + Type<DB>,
    for<'x> Option<i64>: Encode<'x, DB> + Type<DB>,
    for<'x> String: Encode<'x, DB> + Type<DB>,
    for<'x> Option<String>: Encode<'x, DB> + Type<DB>,
    for<'x> &'x str: Encode<'x, DB> + Type<DB>,
{
    let mut attached = Vec::new();
    for (position, block) in (1_i64..).zip(blocks) {
        let query = sqlx::query(
            "INSERT INTO site_page_block (page_id, layout, data, layout_data, position)
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(bind_id(page))
        .bind(block.layout.as_str())
        .bind(json_text(&block.data)?)
        .bind(block.layout_data.as_ref().map(json_text).transpose()?)
        .bind(position);
        let id = BlockId::from(insert_id(query, &mut **tx).await?);
        attached.extend((1_i64..).zip(&block.attachments).map(|slot| (id, slot)));
    }
    for chunk in attached.chunks(ATTACHMENTS_PER_INSERT) {
        let mut statement = Statement::<DB>::new(
            "INSERT INTO site_block_attachment (block_id, item_id, media_id, caption, position)
             VALUES ",
        );
        for (index, (block, (place, attachment))) in chunk.iter().enumerate() {
            statement.push(if index == 0 { "(" } else { ", (" });
            statement.bind(bind_id(*block))?.push(", ");
            statement.bind(bind_opt_id(attachment.item_id))?.push(", ");
            statement.bind(bind_opt_id(attachment.media_id))?.push(", ");
            statement.bind(attachment.caption.clone())?.push(", ");
            statement.bind(*place)?.push(")");
        }
        let (sql, arguments) = statement.into_parts();
        sqlx::query_with::<DB, _>(sql, arguments)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}
