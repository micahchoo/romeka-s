//! The rows a page of resource documents reads, one statement per relation over the page's ids.
//!
//! Building one document at a time issued a query per relation per row, about a hundred for a
//! 25-row page, which the perf harness measured as the list endpoint's limiter
//! (`verification/perf/README.md`). Each method here reads one relation for every id at once, so a
//! page costs one statement per relation however many rows it holds. The API's `read/relations.rs`
//! groups the rows by id and walks the annotation levels; `tests/relations_batch.rs` there pins the
//! statement count. An empty id list returns no rows and runs no statement.
//!
//! The orders match the per-row repository reads each method batches: media as `MediaRepo::list`,
//! memberships as `ItemRepo::list_item_sets` and `list_sites`, values as `ValueRepo::list`, and
//! template properties in position order.

use sqlx::{ColumnIndex, Decode, Encode, Executor, IntoArguments, Pool, Row, Sqlite, Type};

use super::media::{MEDIA_FROM, MEDIA_PROJECTION};
use super::media_item::{Rows, bind_item_seen};
use super::query::push_row_visibility;
use super::resources::{ITEM_FROM, ITEM_PROJECTION, ITEM_SET_COLUMNS};
use super::value_visibility::{bind_title_visible, bind_value_visibility, title_property};
use super::{MediaVisibility, Statement, bind_id, fetch_rows};
use crate::DbError;
use crate::backend::Backend;
use crate::ids::{ItemId, ItemSetId, MediaId, PropertyId, ResourceId, SiteId, TemplateId};
use crate::rows::{AssetRow, ItemRow, ItemSetRow, MediaRow, ResourceRow, ValueRow};

/// Ids per statement in a read of records by id. The public site asks about every resource a browse
/// filters, more ids than one statement may bind.
const IDS_PER_STATEMENT: usize = 1000;

/// The relations of a page of resources.
pub struct RelationRepo<'a, DB: Backend = Sqlite> {
    pool: &'a Pool<DB>,
}

impl<'a, DB: Backend> RelationRepo<'a, DB>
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
{
    pub fn new(pool: &'a Pool<DB>) -> Self {
        Self { pool }
    }

    /// The items with these ids, in no particular order.
    pub async fn items(&self, ids: &[ItemId]) -> Result<Vec<ItemRow>, DbError> {
        let head = format!("{ITEM_PROJECTION}{ITEM_FROM} WHERE item.id IN (");
        let mut items = Vec::new();
        for chunk in ids.chunks(IDS_PER_STATEMENT) {
            let ids = chunk.iter().copied().map(bind_id);
            for row in &self.rows_in(&head, ")", ids).await? {
                items.push(ItemRow::from_db_row::<DB>(row)?);
            }
        }
        Ok(items)
    }

    /// The item sets with these ids, in no particular order.
    pub async fn item_sets(&self, ids: &[ItemSetId]) -> Result<Vec<ItemSetRow>, DbError> {
        let rows = self
            .rows_in(
                &format!("{ITEM_SET_COLUMNS} WHERE item_set.id IN ("),
                ")",
                ids.iter().copied().map(bind_id),
            )
            .await?;
        rows.iter().map(ItemSetRow::from_db_row::<DB>).collect()
    }

    /// The media with these ids that `visibility` sees, in no particular order
    /// (`MediaRepo::get_visible` for many).
    pub async fn media(
        &self,
        ids: &[MediaId],
        visibility: MediaVisibility,
    ) -> Result<Vec<MediaRow>, DbError> {
        let head = format!("{MEDIA_PROJECTION}{MEDIA_FROM} WHERE media.id IN (");
        let mut media = Vec::new();
        for chunk in ids.chunks(IDS_PER_STATEMENT) {
            let ids = chunk.iter().copied().map(bind_id);
            for row in &self.seen_rows_in(&head, ids, visibility).await? {
                media.push(MediaRow::from_db_row::<DB>(row)?);
            }
        }
        Ok(media)
    }

    /// The first media of each item, by position then id, that `visibility` may see. An item
    /// without one is absent. `visibility` sees the items: only the media are tested.
    ///
    /// The database picks it, because reading every file of a page of albums to keep one each
    /// holds them all in memory.
    pub async fn first_media_of_items(
        &self,
        items: &[ItemId],
        visibility: MediaVisibility,
    ) -> Result<Vec<MediaRow>, DbError> {
        if items.is_empty() {
            return Ok(Vec::new());
        }
        let statement = first_media_statement::<DB>(items, visibility)?;
        let (sql, arguments) = statement.into_parts();
        let rows: Vec<DB::Row> = fetch_rows(sql, arguments, self.pool).await?;
        rows.iter().map(MediaRow::from_db_row::<DB>).collect()
    }

    /// How many media of each item `visibility` may see, in no particular order. An item without
    /// one is absent. `visibility` sees the items: only the media are tested.
    pub async fn media_counts_of_items(
        &self,
        items: &[ItemId],
        visibility: MediaVisibility,
    ) -> Result<Vec<(ItemId, usize)>, DbError> {
        if items.is_empty() {
            return Ok(Vec::new());
        }
        let statement = media_counts_statement::<DB>(items, visibility)?;
        let (sql, arguments) = statement.into_parts();
        let rows: Vec<DB::Row> = fetch_rows(sql, arguments, self.pool).await?;
        rows.iter()
            .map(|row| {
                let files: i64 = row.try_get("files")?;
                Ok((
                    DB::id(row, "item_id")?,
                    usize::try_from(files).unwrap_or_default(),
                ))
            })
            .collect()
    }

    /// Every media row of the items, by item, then position, then id.
    pub async fn media_of_items(&self, items: &[ItemId]) -> Result<Vec<MediaRow>, DbError> {
        let rows = self
            .rows_in(
                "SELECT resource.*, media.item_id, media.ingester, media.renderer, media.data, \
                 media.source, media.media_type, media.storage_id, media.extension, media.sha256, \
                 media.size, media.has_original, media.has_thumbnails, media.position, media.lang, \
                 media.alt_text \
                 FROM media JOIN resource ON resource.id = media.id \
                 WHERE media.item_id IN (",
                ") ORDER BY media.item_id, media.position, media.id",
                items.iter().copied().map(bind_id),
            )
            .await?;
        rows.iter().map(MediaRow::from_db_row::<DB>).collect()
    }

    /// The `(item, item set)` memberships of the items, by item then item set.
    pub async fn item_sets_of_items(
        &self,
        items: &[ItemId],
    ) -> Result<Vec<(ItemId, ItemSetId)>, DbError> {
        let rows = self
            .rows_in(
                "SELECT item_id, item_set_id FROM item_item_set WHERE item_id IN (",
                ") ORDER BY item_id, item_set_id",
                items.iter().copied().map(bind_id),
            )
            .await?;
        rows.iter()
            .map(|row| Ok((DB::id(row, "item_id")?, DB::id(row, "item_set_id")?)))
            .collect()
    }

    /// Every `(item, item set)` membership of the install, by item then item set.
    pub async fn item_set_pairs(&self) -> Result<Vec<(ItemId, ItemSetId)>, DbError> {
        let rows = sqlx::query::<DB>(
            "SELECT item_id, item_set_id FROM item_item_set ORDER BY item_id, item_set_id",
        )
        .fetch_all(self.pool)
        .await?;
        rows.iter()
            .map(|row| Ok((DB::id(row, "item_id")?, DB::id(row, "item_set_id")?)))
            .collect()
    }

    /// The `(item, site)` memberships of the items, by item then site.
    pub async fn sites_of_items(&self, items: &[ItemId]) -> Result<Vec<(ItemId, SiteId)>, DbError> {
        let rows = self
            .rows_in(
                "SELECT item_id, site_id FROM item_site WHERE item_id IN (",
                ") ORDER BY item_id, site_id",
                items.iter().copied().map(bind_id),
            )
            .await?;
        rows.iter()
            .map(|row| Ok((DB::id(row, "item_id")?, DB::id(row, "site_id")?)))
            .collect()
    }

    /// The first item of each item set by id, with that item's stored primary media.
    ///
    /// `ItemSetRepresentation::primaryMedia` reads the set's first item through `ItemRepo::list`,
    /// which orders by `resource.id` and applies no visibility filter, so the smallest member id
    /// is that item. A set with no member has no row.
    pub async fn first_items(
        &self,
        sets: &[ItemSetId],
    ) -> Result<Vec<(ItemSetId, ItemId, Option<MediaId>)>, DbError> {
        let rows = self
            .rows_in(
                "SELECT member.item_set_id AS item_set_id, item.id AS item_id, \
                 item.primary_media_id AS primary_media_id \
                 FROM (SELECT item_set_id, MIN(item_id) AS item_id FROM item_item_set \
                       WHERE item_set_id IN (",
                ") GROUP BY item_set_id) member \
                 JOIN item ON item.id = member.item_id \
                 ORDER BY member.item_set_id",
                sets.iter().copied().map(bind_id),
            )
            .await?;
        rows.iter()
            .map(|row| {
                Ok((
                    DB::id(row, "item_set_id")?,
                    DB::id(row, "item_id")?,
                    DB::opt_id(row, "primary_media_id")?,
                ))
            })
            .collect()
    }

    /// The assets the resources' `thumbnail_id` names.
    pub async fn thumbnail_assets(
        &self,
        resources: &[ResourceId],
    ) -> Result<Vec<AssetRow>, DbError> {
        let rows = self
            .rows_in(
                "SELECT * FROM asset WHERE id IN (SELECT thumbnail_id FROM resource \
                 WHERE thumbnail_id IS NOT NULL AND id IN (",
                "))",
                resources.iter().copied().map(bind_id),
            )
            .await?;
        rows.iter().map(AssetRow::from_db_row::<DB>).collect()
    }

    /// Every value on the resources that `visibility` may see, by resource then id.
    pub async fn values_of(
        &self,
        resources: &[ResourceId],
        visibility: MediaVisibility,
    ) -> Result<Vec<ValueRow>, DbError> {
        self.values_where(
            "resource_id",
            resources,
            visibility,
            " ORDER BY v.resource_id, v.id",
        )
        .await
    }

    /// Every value whose `value_resource_id` is one of the resources and that `visibility` may
    /// see, by id.
    pub async fn values_pointing_at(
        &self,
        resources: &[ResourceId],
        visibility: MediaVisibility,
    ) -> Result<Vec<ValueRow>, DbError> {
        self.values_where("value_resource_id", resources, visibility, " ORDER BY v.id")
            .await
    }

    async fn values_where(
        &self,
        column: &str,
        resources: &[ResourceId],
        visibility: MediaVisibility,
        order: &str,
    ) -> Result<Vec<ValueRow>, DbError> {
        if resources.is_empty() {
            return Ok(Vec::new());
        }
        let mut statement =
            Statement::<DB>::new(&format!("SELECT v.* FROM value v WHERE v.{column} IN ("));
        for (index, id) in resources.iter().enumerate() {
            if index > 0 {
                statement.push(", ");
            }
            statement.bind(bind_id(*id))?;
        }
        statement.push(")");
        bind_value_visibility(&mut statement, visibility, "v")?;
        statement.push(order);
        let (sql, arguments) = statement.into_parts();
        let rows: Vec<DB::Row> = fetch_rows(sql, arguments, self.pool).await?;
        rows.iter().map(ValueRow::from_db_row::<DB>).collect()
    }

    /// The `resource` rows with these ids, in no particular order.
    pub async fn resources(&self, ids: &[ResourceId]) -> Result<Vec<ResourceRow>, DbError> {
        let rows = self
            .rows_in(
                "SELECT * FROM resource WHERE id IN (",
                ")",
                ids.iter().copied().map(bind_id),
            )
            .await?;
        rows.iter().map(ResourceRow::from_db_row::<DB>).collect()
    }

    /// [`Self::resources`] cut to the rows `visibility` sees: each is public or the caller's own,
    /// and so is the item of a media.
    pub async fn visible_resources(
        &self,
        ids: &[ResourceId],
        visibility: MediaVisibility,
    ) -> Result<Vec<ResourceRow>, DbError> {
        let head = "SELECT * FROM resource WHERE id IN (";
        let mut seen = Vec::new();
        for chunk in ids.chunks(IDS_PER_STATEMENT) {
            let ids = chunk.iter().copied().map(bind_id);
            for row in &self.seen_rows_in(head, ids, visibility).await? {
                seen.push(ResourceRow::from_db_row::<DB>(row)?);
            }
        }
        Ok(seen)
    }

    /// The title each resource shows to `visibility` where its stored `title` came from a value
    /// `visibility` may not see: the first non-empty value of the title property it may see, or
    /// `None`. A resource whose stored title the caller may see is absent.
    ///
    /// `ResourceTitleHydrator` stores the first non-empty value of the template's title property
    /// (`dcterms:title` without one) whatever that value's visibility, and every upstream read
    /// prints that column. The port prints a title only from a value the caller may read.
    pub async fn hidden_titles(
        &self,
        ids: &[ResourceId],
        visibility: MediaVisibility,
    ) -> Result<Vec<(ResourceId, Option<String>)>, DbError> {
        if visibility == MediaVisibility::All {
            return Ok(Vec::new());
        }
        let mut shown = Vec::new();
        for chunk in ids.chunks(IDS_PER_STATEMENT) {
            let statement = hidden_titles_statement::<DB>(chunk, visibility)?;
            let (sql, arguments) = statement.into_parts();
            let rows: Vec<DB::Row> = fetch_rows(sql, arguments, self.pool).await?;
            for row in &rows {
                shown.push((DB::id(row, "id")?, DB::opt_text(row, "shown")?));
            }
        }
        Ok(shown)
    }

    /// The `(template, property)` pairs of the templates, by template, then position, then id.
    pub async fn template_properties(
        &self,
        templates: &[TemplateId],
    ) -> Result<Vec<(TemplateId, PropertyId)>, DbError> {
        let rows = self
            .rows_in(
                "SELECT resource_template_id, property_id FROM resource_template_property \
                 WHERE resource_template_id IN (",
                ") ORDER BY resource_template_id, position, id",
                templates.iter().copied().map(bind_id),
            )
            .await?;
        rows.iter()
            .map(|row| {
                Ok((
                    DB::id(row, "resource_template_id")?,
                    DB::id(row, "property_id")?,
                ))
            })
            .collect()
    }

    /// Run `head`, the ids as a `?` list, then the test of who sees each `resource` row and, for a
    /// media, its item. No ids, no statement.
    async fn seen_rows_in(
        &self,
        head: &str,
        ids: impl ExactSizeIterator<Item = i64>,
        visibility: MediaVisibility,
    ) -> Result<Vec<DB::Row>, DbError> {
        if ids.len() == 0 {
            return Ok(Vec::new());
        }
        let mut statement = Statement::<DB>::new(head);
        for (index, id) in ids.enumerate() {
            if index > 0 {
                statement.push(", ");
            }
            statement.bind(id)?;
        }
        statement.push(")");
        push_row_visibility(&mut statement, visibility, "resource")?;
        bind_item_seen(&mut statement, visibility, "resource", Rows::Named)?;
        let (sql, arguments) = statement.into_parts();
        fetch_rows(sql, arguments, self.pool).await
    }

    /// Run `head`, the ids as a `?` list, then `tail`. No ids, no statement.
    async fn rows_in(
        &self,
        head: &str,
        tail: &str,
        ids: impl ExactSizeIterator<Item = i64>,
    ) -> Result<Vec<DB::Row>, DbError> {
        if ids.len() == 0 {
            return Ok(Vec::new());
        }
        let mut statement = Statement::<DB>::new(head);
        for (index, id) in ids.enumerate() {
            if index > 0 {
                statement.push(", ");
            }
            statement.bind(id)?;
        }
        statement.push(tail);
        let (sql, arguments) = statement.into_parts();
        fetch_rows(sql, arguments, self.pool).await
    }
}

/// The statement [`RelationRepo::first_media_of_items`] runs.
fn first_media_statement<DB: Backend>(
    items: &[ItemId],
    visibility: MediaVisibility,
) -> Result<Statement<DB>, DbError>
where
    for<'x> i64: Encode<'x, DB> + Type<DB>,
{
    let mut statement = Statement::<DB>::new(&format!(
        "{MEDIA_PROJECTION} FROM (SELECT (SELECT m.id FROM media m JOIN resource r ON r.id = m.id \
         WHERE m.item_id = item.id"
    ));
    push_row_visibility(&mut statement, visibility, "r")?;
    statement.push(" ORDER BY m.position, m.id LIMIT 1) AS media_id FROM item WHERE item.id IN (");
    for (index, id) in items.iter().enumerate() {
        if index > 0 {
            statement.push(", ");
        }
        statement.bind(bind_id(*id))?;
    }
    statement.push(
        ")) shown JOIN media ON media.id = shown.media_id JOIN resource ON resource.id = media.id",
    );
    Ok(statement)
}

/// The statement [`RelationRepo::media_counts_of_items`] runs.
fn media_counts_statement<DB: Backend>(
    items: &[ItemId],
    visibility: MediaVisibility,
) -> Result<Statement<DB>, DbError>
where
    for<'x> i64: Encode<'x, DB> + Type<DB>,
{
    let mut statement = Statement::<DB>::new(
        "SELECT media.item_id AS item_id, COUNT(*) AS files FROM media \
         JOIN resource ON resource.id = media.id WHERE media.item_id IN (",
    );
    push_ids(&mut statement, items)?;
    statement.push(")");
    // The unary plus keeps SQLite off the index on `is_public`, which nearly every row of a
    // public site matches.
    push_row_visibility(&mut statement, visibility, "+resource")?;
    statement.push(" GROUP BY media.item_id");
    Ok(statement)
}

/// The statement [`RelationRepo::hidden_titles`] runs for one chunk of ids.
pub(super) fn hidden_titles_statement<DB: Backend>(
    ids: &[ResourceId],
    visibility: MediaVisibility,
) -> Result<Statement<DB>, DbError>
where
    for<'x> i64: Encode<'x, DB> + Type<DB>,
{
    let mut statement = Statement::<DB>::new("SELECT r.id AS id, ");
    push_first_title(&mut statement, visibility)?;
    statement.push(" AS shown FROM resource r WHERE r.title IS NOT NULL AND r.id IN (");
    push_ids(&mut statement, ids)?;
    statement.push(") AND NOT (1 = 1");
    bind_title_visible(&mut statement, visibility, "r")?;
    statement.push(")");
    Ok(statement)
}

/// The title a visitor is shown of each of `ids` that `readers` may open; the others have no row.
pub(super) fn open_titles_statement<DB: Backend>(
    ids: &[ResourceId],
    readers: MediaVisibility,
) -> Result<Statement<DB>, DbError>
where
    for<'x> i64: Encode<'x, DB> + Type<DB>,
{
    let visitor = MediaVisibility::Actor(None);
    let mut statement = Statement::<DB>::new("SELECT r.id AS id, CASE WHEN (1 = 1");
    bind_title_visible(&mut statement, visitor, "r")?;
    statement.push(") THEN r.title ELSE ");
    push_first_title(&mut statement, visitor)?;
    statement.push(" END AS shown FROM resource r WHERE r.id IN (");
    push_ids(&mut statement, ids)?;
    statement.push(")");
    push_row_visibility(&mut statement, readers, "r")?;
    bind_item_seen(&mut statement, readers, "r", Rows::Named)?;
    Ok(statement)
}

/// The first non-empty value of the title property of `r` that `visibility` may see.
fn push_first_title<DB: Backend>(
    statement: &mut Statement<DB>,
    visibility: MediaVisibility,
) -> Result<(), DbError>
where
    for<'x> i64: Encode<'x, DB> + Type<DB>,
{
    statement.push(&format!(
        "(SELECT v.value FROM value v WHERE v.resource_id = r.id \
         AND v.value IS NOT NULL AND v.value <> '' AND +v.property_id = {}",
        title_property("r")
    ));
    bind_value_visibility(statement, visibility, "v")?;
    statement.push(" ORDER BY v.id LIMIT 1)");
    Ok(())
}

pub(super) fn push_ids<DB: Backend>(
    statement: &mut Statement<DB>,
    ids: &[impl Copy + Into<u64>],
) -> Result<(), DbError>
where
    for<'x> i64: Encode<'x, DB> + Type<DB>,
{
    for (index, id) in ids.iter().enumerate() {
        if index > 0 {
            statement.push(", ");
        }
        statement.bind(bind_id(*id))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use sqlx::{AssertSqlSafe, SqlSafeStr, SqlStr};

    use super::*;
    use crate::ids::UserId;
    use crate::{migrate, open_memory};

    fn explained(sql: SqlStr) -> SqlStr {
        AssertSqlSafe(format!("EXPLAIN QUERY PLAN {}", sql.as_str())).into_sql_str()
    }

    /// The files of each item are read through the index on the item, for every caller.
    #[tokio::test]
    async fn first_media_reads_the_files_of_each_item_only() {
        let pool = open_memory().await.expect("open in-memory database");
        migrate(&pool).await.expect("apply migrations");
        for visibility in [
            MediaVisibility::All,
            MediaVisibility::Actor(None),
            MediaVisibility::Actor(Some(UserId(1))),
        ] {
            let (sql, arguments) =
                first_media_statement::<Sqlite>(&[ItemId(1), ItemId(2)], visibility)
                    .unwrap()
                    .into_parts();
            let sql = explained(sql);
            let rows = fetch_rows(sql, arguments, &pool).await.unwrap();
            let plan: Vec<String> = rows
                .iter()
                .map(|row| Sqlite::text(row, "detail").unwrap())
                .collect();
            assert!(
                plan.contains(
                    &"SEARCH m USING COVERING INDEX item_position (item_id=?)".to_string()
                ),
                "{visibility:?}: {plan:#?}"
            );
            assert!(
                !plan
                    .iter()
                    .any(|step| step.starts_with("SCAN") || step.starts_with("USE TEMP B-TREE")),
                "{visibility:?}: {plan:#?}"
            );
        }
    }

    /// So are the files a card counts, whatever the number of public records.
    #[tokio::test]
    async fn media_counts_read_the_files_of_each_item_only() {
        let pool = open_memory().await.expect("open in-memory database");
        migrate(&pool).await.expect("apply migrations");
        for visibility in [
            MediaVisibility::All,
            MediaVisibility::Actor(None),
            MediaVisibility::Actor(Some(UserId(1))),
        ] {
            let (sql, arguments) =
                media_counts_statement::<Sqlite>(&[ItemId(1), ItemId(2)], visibility)
                    .unwrap()
                    .into_parts();
            let sql = explained(sql);
            let rows = fetch_rows(sql, arguments, &pool).await.unwrap();
            let plan: Vec<String> = rows
                .iter()
                .map(|row| Sqlite::text(row, "detail").unwrap())
                .collect();
            let want = [
                "SEARCH media USING COVERING INDEX ix_media_item_id (item_id=?)",
                "SEARCH resource USING INTEGER PRIMARY KEY (rowid=?)",
            ];
            assert_eq!(plan, want, "{visibility:?}");
        }
    }

    /// A database has no planner statistics unless someone runs `ANALYZE`, and without them SQLite
    /// is free to read every public value, or every title, once per resource.
    #[tokio::test]
    async fn hidden_titles_reads_the_values_of_each_resource_only() {
        let pool = open_memory().await.expect("open in-memory database");
        migrate(&pool).await.expect("apply migrations");
        for actor in [None, Some(UserId(1))] {
            let (sql, arguments) = hidden_titles_statement::<Sqlite>(
                &[ResourceId(1), ResourceId(2)],
                MediaVisibility::Actor(actor),
            )
            .unwrap()
            .into_parts();
            let sql = explained(sql);
            let rows = fetch_rows(sql, arguments, &pool).await.unwrap();
            let plan: Vec<String> = rows
                .iter()
                .map(|row| Sqlite::text(row, "detail").unwrap())
                .collect();
            for alias in ["v", "title_any", "title_seen"] {
                let by_resource =
                    format!("SEARCH {alias} USING INDEX ix_value_resource_id (resource_id=?)");
                assert!(plan.contains(&by_resource), "{actor:?} {alias}: {plan:#?}");
            }
            assert!(
                !plan.iter().any(|step| step.contains("ix_value_is_public")
                    || step.contains("ix_value_property_id")),
                "{actor:?}: {plan:#?}"
            );
        }
    }
}
