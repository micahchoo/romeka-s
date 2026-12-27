//! `media` repository.
//!
//! A media file is a `resource` row plus the media columns, sharing the id. The ingester and
//! renderer names are upstream class names (`application/src/Media/*`); this crate stores them and
//! never interprets them.
//!
//! Filters mirror `MediaAdapter::buildQuery`: `item_id`, `media_type`, `ingester`, `renderer`, plus
//! the parent adapter's `owner_id` and `is_public`. The port adds `kinds`, the `romeka_kind` filter.

use sqlx::{ColumnIndex, Decode, Encode, Executor, IntoArguments, Pool, Sqlite, Type};

use super::import_writes::ImportWrites;
use super::media_item::{Rows, bind_item_seen};
use super::query::push_row_visibility;
use super::resources::{insert_resource, update_resource_columns};
use super::{
    MediaVisibility, Paging, QueryFilter, Statement, bind_id, fetch_mapped, fetch_rows, push_paging,
};
use crate::DbError;
use crate::backend::Backend;
use crate::ids::{ClassId, ItemId, MediaId, TemplateId, UserId};
use crate::rows::{MediaRow, NewMedia, resource_type};

/// A list filter for `media`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MediaFilter {
    pub item_id: Option<ItemId>,
    pub ingester: Option<String>,
    pub renderer: Option<String>,
    pub media_type: Option<String>,
    /// `romeka_kind`: media of one of these port kind names
    /// (`MediaKind::name`). `None` adds no filter; an empty list matches no row.
    pub kinds: Option<super::query::MediaKindFilter>,
    pub owner_id: Option<UserId>,
    /// Media of any of these classes. Empty adds no filter.
    pub resource_class_ids: Vec<ClassId>,
    /// Media of any of these templates. Empty adds no filter.
    pub resource_template_ids: Vec<TemplateId>,
    pub is_public: Option<bool>,
    /// `romeka_item_is_public`: media whose item has this visibility.
    pub item_is_public: Option<bool>,
}

/// One window of media and the number of media the filter matches.
#[derive(Debug, Clone, PartialEq)]
pub struct MediaPage {
    pub total: i64,
    pub rows: Vec<MediaRow>,
}

pub(super) const MEDIA_PROJECTION: &str =
    "SELECT resource.*, media.item_id, media.ingester, media.renderer,
     media.data, media.source, media.media_type, media.storage_id, media.extension, media.sha256,
     media.size, media.has_original, media.has_thumbnails, media.position, media.lang,
     media.alt_text";
pub(super) const MEDIA_FROM: &str = " FROM media JOIN resource ON resource.id = media.id";

/// What decides who may fetch a media's stored files: the media's visibility and its item's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaFileOwner {
    pub media_id: MediaId,
    /// `media.extension`, the suffix of the original's storage path.
    pub extension: Option<String>,
    /// `media.media_type`, the type the file answers with.
    pub media_type: Option<String>,
    /// `media.source`, the name a download is saved under.
    pub source: Option<String>,
    pub media_is_public: bool,
    pub media_owner_id: Option<UserId>,
    pub item_is_public: bool,
    pub item_owner_id: Option<UserId>,
}

/// [`MediaRepo::mark_thumbnails`] on the caller's connection.
pub(super) async fn mark_thumbnails<DB: Backend>(
    conn: &mut DB::Connection,
    id: MediaId,
) -> Result<bool, DbError>
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: IntoArguments<DB>,
    for<'x> i64: Encode<'x, DB> + Type<DB>,
{
    let done = sqlx::query::<DB>("UPDATE media SET has_thumbnails = 1 WHERE id = ?")
        .bind(bind_id(id))
        .execute(&mut *conn)
        .await?;
    Ok(DB::rows_affected(&done) > 0)
}

/// `media` rows.
pub struct MediaRepo<'a, DB: Backend = Sqlite> {
    pub(super) pool: &'a Pool<DB>,
}

impl<'a, DB: Backend> MediaRepo<'a, DB>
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
    pub fn new(pool: &'a Pool<DB>) -> Self {
        Self { pool }
    }

    pub async fn create(&self, new: &NewMedia) -> Result<MediaRow, DbError> {
        let mut tx = self.pool.begin().await?;
        let row = Self::insert(&mut tx, new).await?;
        tx.commit().await?;
        Ok(row)
    }

    /// The position after the item's last media: `max(position) + 1`, or 1 when the item holds
    /// no media or none of them names a position. A media created on an existing item takes it, so
    /// the new media comes after the ones already there.
    pub async fn next_position(&self, item: ItemId) -> Result<i64, DbError> {
        let mut conn = self.pool.acquire().await?;
        let last = Self::last_position(&mut conn, item).await?;
        Ok(last.saturating_add(1))
    }

    /// The position of the item's last media, or 0 when none names one, read on the caller's
    /// connection, so a transaction that adds media sees its own.
    pub(crate) async fn last_position(
        conn: &mut DB::Connection,
        item: ItemId,
    ) -> Result<i64, DbError> {
        let last: Option<i64> =
            sqlx::query_scalar("SELECT MAX(media.position) FROM media WHERE media.item_id = ?")
                .bind(bind_id(item))
                .fetch_one(conn)
                .await?;
        Ok(last.unwrap_or(0))
    }

    /// Insert a media on the caller's connection, so it can join a larger transaction.
    pub(crate) async fn insert(
        conn: &mut DB::Connection,
        new: &NewMedia,
    ) -> Result<MediaRow, DbError> {
        let resource = insert_resource(conn, &new.resource, resource_type::MEDIA).await?;
        sqlx::query(
            "INSERT INTO media
                 (id, item_id, ingester, renderer, data, source, media_type, storage_id, extension,
                  sha256, size, has_original, has_thumbnails, position, lang, alt_text)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(bind_id(resource.id))
        .bind(bind_id(new.item_id))
        .bind(&new.ingester)
        .bind(&new.renderer)
        .bind(
            new.data
                .as_ref()
                .map(serde_json::to_string)
                .transpose()
                .map_err(database_json)?,
        )
        .bind(&new.source)
        .bind(&new.media_type)
        .bind(&new.storage_id)
        .bind(&new.extension)
        .bind(&new.sha256)
        .bind(new.size)
        .bind(new.has_original)
        .bind(new.has_thumbnails)
        .bind(new.position)
        .bind(&new.lang)
        .bind(&new.alt_text)
        .execute(&mut *conn)
        .await?;
        Ok(MediaRow {
            resource,
            item_id: new.item_id,
            ingester: new.ingester.clone(),
            renderer: new.renderer.clone(),
            data: new.data.clone(),
            source: new.source.clone(),
            media_type: new.media_type.clone(),
            storage_id: new.storage_id.clone(),
            extension: new.extension.clone(),
            sha256: new.sha256.clone(),
            size: new.size,
            has_original: new.has_original,
            has_thumbnails: new.has_thumbnails,
            position: new.position,
            lang: new.lang.clone(),
            alt_text: new.alt_text.clone(),
        })
    }

    pub async fn get(&self, id: MediaId) -> Result<Option<MediaRow>, DbError> {
        let sql = format!("{MEDIA_PROJECTION}{MEDIA_FROM} WHERE media.id = ?");
        let row = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(bind_id(id))
            .fetch_optional(self.pool)
            .await?;
        row.as_ref().map(MediaRow::from_db_row::<DB>).transpose()
    }

    /// The media with this id when `visibility` sees it, and `None` as for a missing one when it
    /// does not: the media and its item are each public or the caller's own.
    pub async fn get_visible(
        &self,
        id: MediaId,
        visibility: MediaVisibility,
    ) -> Result<Option<MediaRow>, DbError> {
        let mut statement = Statement::<DB>::new(MEDIA_PROJECTION);
        statement.push(MEDIA_FROM).push(" WHERE media.id = ");
        statement.bind(bind_id(id))?;
        push_row_visibility(&mut statement, visibility, "resource")?;
        bind_item_seen(&mut statement, visibility, "resource", Rows::Named)?;
        let (sql, arguments) = statement.into_parts();
        let rows: Vec<DB::Row> = fetch_rows(sql, arguments, self.pool).await?;
        rows.first().map(MediaRow::from_db_row::<DB>).transpose()
    }

    pub async fn update(&self, row: &MediaRow) -> Result<bool, DbError> {
        let mut tx = self.pool.begin().await?;
        let found = Self::write(&mut tx, row).await?;
        tx.commit().await?;
        Ok(found)
    }

    /// Write every column of a media on the caller's connection. False when it is gone.
    pub(super) async fn write(conn: &mut DB::Connection, row: &MediaRow) -> Result<bool, DbError> {
        if !update_resource_columns(&mut *conn, &row.resource).await? {
            return Ok(false);
        }
        let data = row
            .data
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(database_json)?;
        sqlx::query(
            "UPDATE media
             SET item_id = ?, ingester = ?, renderer = ?, data = ?, source = ?, media_type = ?,
                 storage_id = ?, extension = ?, sha256 = ?, size = ?, has_original = ?,
                 has_thumbnails = ?, position = ?, lang = ?, alt_text = ?
             WHERE id = ?",
        )
        .bind(bind_id(row.item_id))
        .bind(&row.ingester)
        .bind(&row.renderer)
        .bind(data)
        .bind(&row.source)
        .bind(&row.media_type)
        .bind(&row.storage_id)
        .bind(&row.extension)
        .bind(&row.sha256)
        .bind(row.size)
        .bind(row.has_original)
        .bind(row.has_thumbnails)
        .bind(row.position)
        .bind(&row.lang)
        .bind(&row.alt_text)
        .bind(bind_id(row.resource.id))
        .execute(conn)
        .await?;
        Ok(true)
    }

    /// Say that the thumbnails of a media are in the store. False when the media is gone.
    pub async fn mark_thumbnails(&self, id: MediaId) -> Result<bool, DbError> {
        let mut conn = self.pool.acquire().await?;
        mark_thumbnails::<DB>(&mut conn, id).await
    }

    /// Delete the media row, its values, its resource row and the values that link to it with their
    /// notes. Site blocks and items that point at the media keep their rows and lose the reference
    /// (`ON DELETE SET NULL`).
    pub async fn delete(&self, id: MediaId) -> Result<bool, DbError> {
        let mut tx = self.pool.begin_with(DB::begin_write()).await?;
        let mut writes = ImportWrites::<DB> { conn: &mut tx };
        writes.delete_noted_links(id.as_resource()).await?;
        sqlx::query("DELETE FROM value WHERE resource_id = ?")
            .bind(bind_id(id))
            .execute(&mut *tx)
            .await?;
        let done = sqlx::query("DELETE FROM resource WHERE id = ?")
            .bind(bind_id(id))
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(DB::rows_affected(&done) > 0)
    }

    /// The `(storage_id, extension)` of every media row that names a stored file. A row with no
    /// `storage_id` (an oEmbed or HTML media) has no file and is left out.
    pub async fn stored_names(&self) -> Result<Vec<(String, Option<String>)>, DbError> {
        let rows =
            sqlx::query("SELECT storage_id, extension FROM media WHERE storage_id IS NOT NULL")
                .fetch_all(self.pool)
                .await?;
        rows.iter()
            .map(|row| {
                Ok((
                    DB::text(row, "storage_id")?,
                    DB::opt_text(row, "extension")?,
                ))
            })
            .collect()
    }

    /// The `(storage_id, extension)` of the `each` newest and the `each` oldest media with a stored
    /// original, each media once. Both ends of the primary key, so the cost does not grow with the
    /// archive.
    pub async fn originals_at_both_ends(
        &self,
        each: i64,
    ) -> Result<Vec<(String, Option<String>)>, DbError> {
        let mut found: Vec<(String, Option<String>)> = Vec::new();
        for sql in [
            "SELECT storage_id, extension FROM media
             WHERE has_original = ? AND storage_id IS NOT NULL ORDER BY id DESC LIMIT ?",
            "SELECT storage_id, extension FROM media
             WHERE has_original = ? AND storage_id IS NOT NULL ORDER BY id LIMIT ?",
        ] {
            let rows = sqlx::query(sql)
                .bind(true)
                .bind(each)
                .fetch_all(self.pool)
                .await?;
            for row in &rows {
                let name = (
                    DB::text(row, "storage_id")?,
                    DB::opt_text(row, "extension")?,
                );
                if !found.contains(&name) {
                    found.push(name);
                }
            }
        }
        Ok(found)
    }

    /// The media that stores its files under `storage_id`, with its own visibility and its item's,
    /// so a file request can be answered without loading the whole row. The comparison follows the
    /// column's collation, as the unique key does.
    pub async fn file_owner(&self, storage_id: &str) -> Result<Option<MediaFileOwner>, DbError> {
        let row = sqlx::query(
            "SELECT media.id, media.extension, media.media_type, media.source,
                 media_resource.is_public AS media_is_public,
                 media_resource.owner_id AS media_owner_id,
                 item_resource.is_public AS item_is_public,
                 item_resource.owner_id AS item_owner_id
             FROM media
             JOIN resource media_resource ON media_resource.id = media.id
             JOIN resource item_resource ON item_resource.id = media.item_id
             WHERE media.storage_id = ?",
        )
        .bind(storage_id)
        .fetch_optional(self.pool)
        .await?;
        row.map(|row| {
            Ok(MediaFileOwner {
                media_id: DB::id(&row, "id")?,
                extension: DB::opt_text(&row, "extension")?,
                media_type: DB::opt_text(&row, "media_type")?,
                source: DB::opt_text(&row, "source")?,
                media_is_public: DB::boolean(&row, "media_is_public")?,
                media_owner_id: DB::opt_id(&row, "media_owner_id")?,
                item_is_public: DB::boolean(&row, "item_is_public")?,
                item_owner_id: DB::opt_id(&row, "item_owner_id")?,
            })
        })
        .transpose()
    }

    pub async fn list(
        &self,
        filter: &MediaFilter,
        paging: &Paging,
    ) -> Result<Vec<MediaRow>, DbError> {
        self.list_filtered(
            filter,
            &QueryFilter::default(),
            MediaVisibility::All,
            paging,
        )
        .await
    }

    /// `list` with the advanced search parameters of `MediaAdapter::buildQuery`
    /// and its parent on top ([`QueryFilter`]), cut to the media `visibility` sees.
    ///
    /// `query.visibility` says whose values the property rows match, which a public site page
    /// reads as a visitor whoever asks, so it does not say who sees the rows here.
    pub async fn list_filtered(
        &self,
        filter: &MediaFilter,
        query: &QueryFilter,
        visibility: MediaVisibility,
        paging: &Paging,
    ) -> Result<Vec<MediaRow>, DbError> {
        let mut statement = Statement::<DB>::new(MEDIA_PROJECTION);
        statement.push(MEDIA_FROM).push(" WHERE 1 = 1");
        push_filter(&mut statement, filter, query)?;
        push_seen(&mut statement, visibility)?;
        statement.push(MEDIA_ORDER);
        push_paging(&mut statement, paging)?;
        let (sql, arguments) = statement.into_parts();
        let rows: Vec<DB::Row> = fetch_rows(sql, arguments, self.pool).await?;
        rows.iter().map(MediaRow::from_db_row::<DB>).collect()
    }

    /// The id of every media `visibility` sees, ascending: the rows a media list with no filter
    /// totals, for a count that reads nothing else of them.
    pub async fn visible_ids(&self, visibility: MediaVisibility) -> Result<Vec<MediaId>, DbError> {
        let filter = MediaFilter::default();
        let query = QueryFilter {
            visibility,
            ..QueryFilter::default()
        };
        let mut statement = Statement::<DB>::new("SELECT media.id AS id");
        push_matching(&mut statement, &filter, &query)?;
        statement.push(" ORDER BY media.id");
        let (sql, arguments) = statement.into_parts();
        let rows: Vec<DB::Row> = fetch_rows(sql, arguments, self.pool).await?;
        rows.iter().map(|row| DB::id(row, "id")).collect()
    }

    /// The media of one window in id order, and the total the filter matches, in one statement
    /// (`ItemRepo::window` is the item half). `query.visibility` says who reads: every row for
    /// `view-all`, else the media that are public or the caller's own, of such an item.
    ///
    /// `limit` and `offset` are zero or more: SQLite reads a negative `LIMIT` as no limit, and
    /// MySQL refuses it.
    ///
    /// A window past the last row, or of no rows, returns no row to carry the total, so only those
    /// run a second statement to count.
    pub async fn window(
        &self,
        filter: &MediaFilter,
        query: &QueryFilter,
        descending: bool,
        limit: i64,
        offset: i64,
    ) -> Result<MediaPage, DbError> {
        let mut statement = Statement::<DB>::new(MEDIA_PROJECTION);
        statement.push(", (SELECT COUNT(*)");
        push_matching(&mut statement, filter, query)?;
        statement.push(") AS total");
        push_matching(&mut statement, filter, query)?;
        statement.push(if descending {
            " ORDER BY resource.id DESC"
        } else {
            " ORDER BY resource.id"
        });
        push_paging(&mut statement, &Paging::new(limit, offset))?;
        let (sql, arguments) = statement.into_parts();
        let rows = fetch_mapped(sql, arguments, self.pool, |row| {
            Ok((DB::int(row, "total")?, MediaRow::from_db_row::<DB>(row)?))
        })
        .await?;
        let total = match rows.first() {
            Some((total, _)) => *total,
            None if offset == 0 && limit > 0 => 0,
            None => {
                let mut statement = Statement::<DB>::new("SELECT COUNT(*) AS total");
                push_matching(&mut statement, filter, query)?;
                let (sql, arguments) = statement.into_parts();
                let rows: Vec<DB::Row> = fetch_rows(sql, arguments, self.pool).await?;
                rows.first().map_or(Ok(0), |row| DB::int(row, "total"))?
            }
        };
        let rows = rows.into_iter().map(|(_, row)| row).collect();
        Ok(MediaPage { total, rows })
    }
}

/// The `FROM` and `WHERE` of the media a window's caller may see.
fn push_matching<DB: Backend>(
    statement: &mut Statement<DB>,
    filter: &MediaFilter,
    query: &QueryFilter,
) -> Result<(), DbError>
where
    for<'x> i64: Encode<'x, DB> + Type<DB>,
    for<'x> bool: Encode<'x, DB> + Type<DB>,
    for<'x> String: Encode<'x, DB> + Type<DB>,
{
    statement.push(MEDIA_FROM).push(" WHERE 1 = 1");
    push_filter(statement, filter, query)?;
    push_seen(statement, query.visibility)
}

/// Upstream orders media within an item by `position` (`Entity/Item.php`, `@OrderBy`); MySQL sorts
/// NULL first in ascending order, and so does SQLite, so a plain `position` keeps the same order.
/// The id breaks ties.
const MEDIA_ORDER: &str = " ORDER BY media.item_id, media.position, media.id";

/// The media of a list that `visibility` sees: the media, and its item.
///
/// The unary plus keeps SQLite off the index on `is_public`, which matches nearly every media of a
/// public archive and gives up the list's own order. It changes no result, and MySQL drops it when
/// it parses.
fn push_seen<DB: Backend>(
    statement: &mut Statement<DB>,
    visibility: MediaVisibility,
) -> Result<(), DbError>
where
    for<'x> i64: Encode<'x, DB> + Type<DB>,
{
    push_row_visibility(statement, visibility, "+resource")?;
    bind_item_seen(statement, visibility, "resource", Rows::List)
}

/// The clauses of a media list's filter, each led by its `AND`.
fn push_filter<DB: Backend>(
    statement: &mut Statement<DB>,
    filter: &MediaFilter,
    query: &QueryFilter,
) -> Result<(), DbError>
where
    for<'x> i64: Encode<'x, DB> + Type<DB>,
    for<'x> bool: Encode<'x, DB> + Type<DB>,
    for<'x> String: Encode<'x, DB> + Type<DB>,
{
    if let Some(item_id) = filter.item_id {
        statement.push(" AND media.item_id = ");
        statement.bind(bind_id(item_id))?;
    }
    if let Some(ingester) = &filter.ingester {
        statement.push(" AND media.ingester = ");
        statement.bind(ingester)?;
    }
    if let Some(renderer) = &filter.renderer {
        statement.push(" AND media.renderer = ");
        statement.bind(renderer)?;
    }
    if let Some(media_type) = &filter.media_type {
        statement.push(" AND media.media_type = ");
        statement.bind(media_type)?;
    }
    if let Some(kinds) = &filter.kinds {
        super::query::push_media_kind(statement, kinds)?;
    }
    if let Some(owner_id) = filter.owner_id {
        statement.push(" AND resource.owner_id = ");
        statement.bind(bind_id(owner_id))?;
    }
    super::resources::push_any(statement, "resource_class_id", &filter.resource_class_ids)?;
    super::resources::push_any(
        statement,
        "resource_template_id",
        &filter.resource_template_ids,
    )?;
    if let Some(is_public) = filter.is_public {
        statement.push(" AND resource.is_public = ");
        statement.bind(is_public)?;
    }
    if let Some(item_is_public) = filter.item_is_public {
        statement.push(
            " AND EXISTS (SELECT 1 FROM resource item_resource \
             WHERE item_resource.id = media.item_id AND item_resource.is_public = ",
        );
        statement.bind(item_is_public)?;
        statement.push(")");
    }
    query.push_media(statement)
}

fn database_json(error: serde_json::Error) -> DbError {
    DbError::Column {
        column: "data",
        reason: format!("cannot store as JSON: {error}"),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use crate::ids::UserId;

    /// What a list costs on a public archive is the walk of its own order: no sort, and no search
    /// through the index on `is_public`, which nearly every row is under.
    #[tokio::test]
    async fn a_list_walks_the_media_in_their_own_order() {
        let pool = crate::open_memory().await.unwrap();
        crate::migrate(&pool).await.unwrap();
        for user in [None, Some(UserId(1))] {
            let mut statement = Statement::<Sqlite>::new("EXPLAIN QUERY PLAN SELECT resource.id");
            statement.push(MEDIA_FROM).push(" WHERE 1 = 1");
            push_seen(&mut statement, MediaVisibility::Actor(user)).unwrap();
            statement.push(MEDIA_ORDER);
            let (sql, arguments) = statement.into_parts();
            let steps: Vec<(i64, i64, i64, String)> = sqlx::query_as_with(sql, arguments)
                .fetch_all(&pool)
                .await
                .unwrap();
            let sorts = |step: &str| step.contains("TEMP B-TREE");
            let by_visibility =
                |step: &str| step.starts_with("SEARCH resource USING INDEX is_public");
            assert!(
                !steps
                    .iter()
                    .any(|step| sorts(&step.3) || by_visibility(&step.3)),
                "{user:?}: {steps:#?}"
            );
        }
    }
}
