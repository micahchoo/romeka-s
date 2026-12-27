//! The deletes of an import's undo, each made only while the record is as the undo judged it.
//!
//! An undo reads a record, decides that nobody touched it since the import, and deletes it. Somebody
//! can change it between the two. So the undo takes a [`Seen`] first and judges after, and the
//! delete locks the record and reads the same rows again in its own transaction: when one of them
//! is not as seen, nothing is deleted and the undo judges the record again. The API's delete of an
//! item or a media is the same delete, of the record as it is when the delete arrives.

use std::collections::BTreeSet;

use sqlx::{ColumnIndex, Decode, Encode, Executor, IntoArguments, Type};

use super::bind_id;
use super::import_touched::ImportTouchRepo;
use super::import_writes::ImportWrites;
use super::item_history::{forget_item, images_before, record_each};
use super::rewrites::{lock_item_set, lock_resources};
use super::run_again::Runs;
use super::values::replace_values;
use crate::DbError;
use crate::backend::Backend;
use crate::ids::{ItemId, ResourceId};
use crate::rows::{HistoryStamp, ImportTarget};

/// An item goes with its files, so what somebody does to one of them counts for the item. `blocks`
/// stands for the settings of the page blocks, which name items and media in JSON: a save of a page
/// writes its blocks anew, with new ids.
const ITEM: &str =
    "SELECT 'self' AS what, id, CAST(modified AS CHAR) AS moment FROM resource WHERE id = ?
     UNION ALL SELECT 'link', resource_id, NULL FROM value WHERE value_resource_id = ?
     UNION ALL SELECT 'media', media.id, CAST(resource.modified AS CHAR) FROM media
         JOIN resource ON resource.id = media.id WHERE media.item_id = ?
     UNION ALL SELECT 'media link', value.resource_id, CAST(media.id AS CHAR) FROM media
         JOIN value ON value.value_resource_id = media.id WHERE media.item_id = ?
     UNION ALL SELECT 'note', note.id, CAST(note.modified AS CHAR) FROM media
         JOIN romeka_media_annotation note ON note.media_id = media.id WHERE media.item_id = ?
     UNION ALL SELECT 'page', id, NULL FROM site_block_attachment WHERE item_id = ?
     UNION ALL SELECT 'media page', shown.id, NULL FROM media
         JOIN site_block_attachment shown ON shown.media_id = media.id WHERE media.item_id = ?
     UNION ALL SELECT 'blocks', COALESCE(MAX(id), 0), CAST(COUNT(*) AS CHAR) FROM site_page_block";

/// A media on its own: the item it is in stays, and only a move to another one counts.
const MEDIA: &str =
    "SELECT 'self' AS what, id, CAST(modified AS CHAR) AS moment FROM resource WHERE id = ?
     UNION ALL SELECT 'item', item_id, NULL FROM media WHERE id = ?
     UNION ALL SELECT 'link', resource_id, NULL FROM value WHERE value_resource_id = ?
     UNION ALL SELECT 'note', id, CAST(modified AS CHAR) FROM romeka_media_annotation WHERE media_id = ?
     UNION ALL SELECT 'page', id, NULL FROM site_block_attachment WHERE media_id = ?
     UNION ALL SELECT 'blocks', COALESCE(MAX(id), 0), CAST(COUNT(*) AS CHAR) FROM site_page_block";

const ITEM_SET: &str =
    "SELECT 'self' AS what, id, CAST(modified AS CHAR) AS moment FROM resource WHERE id = ?
     UNION ALL SELECT 'link', resource_id, NULL FROM value WHERE value_resource_id = ?
     UNION ALL SELECT 'member', item_id, NULL FROM item_item_set WHERE item_set_id = ?";

const TEMPLATE: &str =
    "SELECT 'self' AS what, id, NULL AS moment FROM resource_template WHERE id = ?
     UNION ALL SELECT 'user', id, NULL FROM resource WHERE resource_template_id = ?";

const PROPERTY: &str = "SELECT 'self' AS what, id, NULL AS moment FROM property WHERE id = ?
     UNION ALL SELECT DISTINCT 'user', resource_id, NULL FROM value WHERE property_id = ?
     UNION ALL SELECT DISTINCT 'template', resource_template_id, NULL
         FROM resource_template_property WHERE property_id = ?
     UNION ALL SELECT 'title of', id, NULL FROM resource_template WHERE title_property_id = ?
     UNION ALL SELECT 'description of', id, NULL FROM resource_template
         WHERE description_property_id = ?";

/// What an undo judges a record by, as it was at one moment: its last change, what links to it or
/// uses it, and what it holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen(Vec<(String, u64, Option<String>)>);

impl Seen {
    fn is_gone(&self) -> bool {
        self.ids("self").next().is_none()
    }

    fn ids<'s>(&'s self, what: &'s str) -> impl Iterator<Item = u64> + 's {
        self.0
            .iter()
            .filter(move |(named, _, _)| named == what)
            .map(|(_, id, _)| *id)
    }
}

/// How a delete of a record ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Deletion {
    Deleted,
    /// Nothing had the id any more.
    Gone,
    /// It is not as it was seen. Nothing is deleted.
    Changed,
}

impl<DB: Backend> ImportTouchRepo<'_, DB>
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
    /// The record as it is now. Take it before the reads that judge it, so that a change
    /// after them is a change after this.
    pub async fn seen(&self, target: ImportTarget) -> Result<Seen, DbError> {
        let mut conn = self.pool.acquire().await?;
        read::<DB>(&mut conn, target).await
    }

    /// Delete `target` with its values and its search row when it still is as `seen`. An item goes
    /// with its media, all or nothing, and the item of a media gets its search row anew. An item that loses a set gains a history entry under
    /// `stamp`. The stored files of a media are the caller's to delete, once this answers
    /// [`Deletion::Deleted`].
    pub async fn delete_as_seen(
        &self,
        target: ImportTarget,
        seen: &Seen,
        stamp: &HistoryStamp,
    ) -> Result<Deletion, DbError> {
        let mut runs = Runs::default();
        loop {
            match self.delete_once(target, seen, stamp).await {
                Err(error) => runs.again(error).await?,
                done => return done,
            }
        }
    }

    async fn delete_once(
        &self,
        target: ImportTarget,
        seen: &Seen,
        stamp: &HistoryStamp,
    ) -> Result<Deletion, DbError> {
        let mut tx = self.pool.begin_with(DB::begin_write()).await?;
        lock::<DB>(&mut tx, target, seen).await?;
        let now = read::<DB>(&mut tx, target).await?;
        if now.is_gone() || now != *seen {
            tx.rollback().await?;
            return Ok(if now.is_gone() {
                Deletion::Gone
            } else {
                Deletion::Changed
            });
        }
        match target {
            ImportTarget::Item(id) => {
                for media in seen.ids("media") {
                    delete_resource::<DB>(&mut tx, ResourceId(media), "media").await?;
                }
                forget_item::<DB>(&mut tx, id).await?;
                delete_resource::<DB>(&mut tx, id.as_resource(), "items").await?;
            }
            ImportTarget::Media(id) => {
                delete_resource::<DB>(&mut tx, id.as_resource(), "media").await?;
                // The text of the item included this media.
                for item in seen.ids("item") {
                    let mut writes = ImportWrites::<DB>::new(&mut tx);
                    writes.index_item(ItemId(item)).await?;
                }
            }
            ImportTarget::ItemSet(id) => {
                let others: Vec<ResourceId> = seen
                    .ids("member")
                    .chain(seen.ids("link"))
                    .map(ResourceId)
                    .collect();
                let before = images_before::<DB>(&mut tx, &others).await?;
                delete_resource::<DB>(&mut tx, id.as_resource(), "item_sets").await?;
                record_each::<DB>(&mut tx, &before, stamp).await?;
            }
            ImportTarget::ResourceTemplate(id) => {
                sqlx::query(
                    "DELETE FROM resource_template_property WHERE resource_template_id = ?",
                )
                .bind(bind_id(id))
                .execute(&mut *tx)
                .await?;
                sqlx::query("DELETE FROM resource_template WHERE id = ?")
                    .bind(bind_id(id))
                    .execute(&mut *tx)
                    .await?;
            }
            ImportTarget::Property(id) => {
                sqlx::query("DELETE FROM property WHERE id = ?")
                    .bind(bind_id(id))
                    .execute(&mut *tx)
                    .await?;
            }
        }
        tx.commit().await?;
        Ok(Deletion::Deleted)
    }
}

async fn read<DB: Backend>(conn: &mut DB::Connection, target: ImportTarget) -> Result<Seen, DbError>
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: IntoArguments<DB>,
    for<'x> i64: Encode<'x, DB> + Type<DB>,
{
    let sql = match target {
        ImportTarget::Item(_) => ITEM,
        ImportTarget::Media(_) => MEDIA,
        ImportTarget::ItemSet(_) => ITEM_SET,
        ImportTarget::ResourceTemplate(_) => TEMPLATE,
        ImportTarget::Property(_) => PROPERTY,
    };
    let mut query = sqlx::query(sql);
    for _ in sql.matches('?') {
        query = query.bind(target.raw_id());
    }
    let rows = query.fetch_all(conn).await?;
    let mut seen = rows
        .iter()
        .map(|row| {
            Ok((
                DB::text(row, "what")?,
                DB::id(row, "id")?,
                DB::opt_text(row, "moment")?,
            ))
        })
        .collect::<Result<Vec<_>, DbError>>()?;
    seen.sort_unstable();
    Ok(Seen(seen))
}

/// Lock the rows that every write which would change what was `seen` waits for: an edit of a record
/// writes its `resource` row, and a new link, file, note, member or user of a record names its row
/// in a foreign key, which the database reads under a lock. All of it comes before the first
/// plain read, which MySQL and MariaDB answer the later ones from.
async fn lock<DB: Backend>(
    conn: &mut DB::Connection,
    target: ImportTarget,
    seen: &Seen,
) -> Result<(), DbError>
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: IntoArguments<DB>,
    for<'x> i64: Encode<'x, DB> + Type<DB>,
{
    let rows: Vec<(&str, u64)> = match target {
        ImportTarget::Item(id) => vec![("resource", id.0), ("item", id.0)],
        // The item too: its text is written from the media that are left.
        ImportTarget::Media(id) => seen
            .ids("item")
            .map(|item| ("resource", item))
            .chain([("resource", id.0), ("media", id.0)])
            .collect(),
        ImportTarget::ItemSet(id) => {
            let resources: BTreeSet<ResourceId> = seen
                .ids("member")
                .chain(seen.ids("link"))
                .chain([id.0])
                .map(ResourceId)
                .collect();
            lock_resources::<DB>(&mut *conn, resources.iter()).await?;
            return lock_item_set::<DB>(conn, id).await;
        }
        ImportTarget::ResourceTemplate(id) => vec![("resource_template", id.0)],
        ImportTarget::Property(id) => vec![("property", id.0)],
    };
    let update = DB::for_update();
    if update.is_empty() {
        return Ok(());
    }
    if matches!(target, ImportTarget::Item(_) | ImportTarget::Media(_)) {
        // The place where the next block goes: this waits for a save of a page, and the next save
        // waits for this. It comes first, because such a save waits for the items it shows.
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT id FROM site_page_block ORDER BY id DESC LIMIT 1{update}"
        )))
        .fetch_optional(&mut *conn)
        .await?;
    }
    for (table, id) in rows {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT id FROM {table} WHERE id = ?{update}"
        )))
        .bind(bind_id(id))
        .fetch_optional(&mut *conn)
        .await?;
    }
    if let ImportTarget::Item(id) = target {
        let files: Vec<ResourceId> = seen.ids("media").map(ResourceId).collect();
        lock_resources::<DB>(&mut *conn, files.iter()).await?;
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT id FROM media WHERE item_id = ? ORDER BY id{update}"
        )))
        .bind(bind_id(id))
        .fetch_all(&mut *conn)
        .await?;
    }
    Ok(())
}

/// Delete a resource with its values, the values that link to it, the notes on both and its search row.
async fn delete_resource<DB: Backend>(
    conn: &mut DB::Connection,
    id: ResourceId,
    name: &'static str,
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
    replace_values::<DB>(&mut *conn, id, &[]).await?;
    let mut writes = ImportWrites::<DB> { conn: &mut *conn };
    writes.delete_noted_links(id).await?;
    sqlx::query("DELETE FROM resource WHERE id = ?")
        .bind(bind_id(id))
        .execute(&mut *conn)
        .await?;
    sqlx::query("DELETE FROM fulltext_search WHERE id = ? AND resource = ?")
        .bind(bind_id(id))
        .bind(name)
        .execute(&mut *conn)
        .await?;
    Ok(())
}
