//! `value` repository.
//!
//! Upstream has no `ValueAdapter`; values are read and written through their resource. The
//! ordering below matches the one upstream guarantees: `Entity/Resource.php` orders values by id
//! ascending.

use std::collections::HashSet;

use sqlx::{ColumnIndex, Decode, Encode, Executor, IntoArguments, Pool, Sqlite, Type};

use super::own_notes::own_notes;
use super::relations::push_ids;
use super::{Paging, Statement, bind_id, bind_opt_id, fetch_rows, insert_id, push_paging};
use crate::DbError;
use crate::backend::Backend;
use crate::ids::{AnnotationId, ItemId, PropertyId, ResourceId, ValueId};
use crate::rows::{
    HistoryStamp, ImportResource, NewValue, ValueContent, ValueRow, ValueTree, resource_type,
};

use super::import_writes::ImportWrites;
use super::resources::insert_resource;
use super::run_again::Runs;

/// One value text a property sort reads ([`ValueRepo::sort_values`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SortValue {
    pub resource_id: ResourceId,
    pub text: String,
    pub is_public: bool,
}

/// Every value of one resource in one property. The plus sign keeps SQLite on the index of the
/// resource: without `ANALYZE` it takes the index of the property, and reads the whole archive's
/// values of that property.
const VALUES_OF_PROPERTY: &str =
    "SELECT * FROM value WHERE resource_id = ? AND +property_id = ? ORDER BY id";

/// `value` rows.
pub struct ValueRepo<'a, DB: Backend = Sqlite> {
    pub(super) pool: &'a Pool<DB>,
}

impl<'a, DB: Backend> ValueRepo<'a, DB>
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

    pub async fn create(&self, new: &NewValue) -> Result<ValueRow, DbError> {
        let mut conn = self.pool.acquire().await?;
        let id = insert_value(&mut conn, new).await?;
        Ok(ValueRow {
            id,
            resource_id: new.resource_id,
            property_id: new.property_id,
            value_resource_id: new.value_resource_id,
            value_annotation_id: new.value_annotation_id,
            r#type: new.r#type.clone(),
            lang: new.lang.clone(),
            value: new.value.clone(),
            uri: new.uri.clone(),
            is_public: new.is_public,
        })
    }

    /// Delete some of a resource's values, with their annotations, and insert new ones, all in one
    /// transaction: a failed insert keeps the values it would have replaced. An id that is not a
    /// value of this resource deletes nothing. A new value may name the deleted one whose id, and
    /// so whose place, it takes. The same transaction writes the resource's title and index row and,
    /// when it is an item, its history entry under `stamp`.
    pub async fn rewrite(
        &self,
        target: ImportResource,
        delete: &[ValueId],
        insert: &[(Option<ValueId>, ValueContent)],
        stamp: &HistoryStamp,
    ) -> Result<(), DbError> {
        let resource_id = target.id();
        let mut tx = self.pool.begin_with(DB::begin_write()).await?;
        let item = ItemId::from(u64::from(resource_id));
        let before = ImportWrites::<DB>::new(&mut tx)
            .before_image(ImportResource::Item(item))
            .await?;
        if !delete.is_empty() {
            let mut writes = ImportWrites::<DB>::new(&mut tx);
            for row in writes.values_of(resource_id).await? {
                if delete.contains(&row.id) {
                    writes.delete_value(&row).await?;
                }
            }
        }
        for (place, content) in insert {
            let new = content.on(resource_id);
            match place {
                Some(place) => insert_value_at(&mut tx, *place, &new).await?,
                None => {
                    insert_value(&mut tx, &new).await?;
                }
            }
        }
        let mut writes = ImportWrites::<DB>::new(&mut tx);
        writes.settle(target).await?;
        if let Some(before) = before {
            writes.record_history(item, Some(&before), stamp).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Replace every value on a resource with `values`, in one transaction that
    /// locks the resource first. The annotation resources the old values carry go
    /// with them, at any depth, and each new annotation is created. Two concurrent
    /// replaces of one resource then end with one set, never the union of both, and
    /// a failure keeps the stored set. An empty `values` clears the resource.
    pub async fn replace_all(
        &self,
        resource_id: ResourceId,
        values: &[ValueTree],
    ) -> Result<(), DbError> {
        let mut runs = Runs::default();
        loop {
            match self.replace_all_once(resource_id, values).await {
                Err(error) => runs.again(error).await?,
                done => return done,
            }
        }
    }

    async fn replace_all_once(
        &self,
        resource_id: ResourceId,
        values: &[ValueTree],
    ) -> Result<(), DbError> {
        let mut tx = self.pool.begin_with(DB::begin_write()).await?;
        let lock = format!("SELECT id FROM resource WHERE id = ?{}", DB::for_update());
        sqlx::query(sqlx::AssertSqlSafe(lock))
            .bind(bind_id(resource_id))
            .fetch_optional(&mut *tx)
            .await?;
        replace_values::<DB>(&mut tx, resource_id, values).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn get(&self, id: ValueId) -> Result<Option<ValueRow>, DbError> {
        let row = sqlx::query("SELECT * FROM value WHERE id = ?")
            .bind(bind_id(id))
            .fetch_optional(self.pool)
            .await?;
        row.as_ref().map(ValueRow::from_db_row::<DB>).transpose()
    }

    /// Write the whole value except its id. Values carry no timestamps.
    pub async fn update(&self, row: &ValueRow) -> Result<bool, DbError> {
        let done = sqlx::query(
            "UPDATE value
             SET resource_id = ?, property_id = ?, value_resource_id = ?, value_annotation_id = ?,
                 type = ?, lang = ?, value = ?, uri = ?, is_public = ?
             WHERE id = ?",
        )
        .bind(bind_id(row.resource_id))
        .bind(bind_id(row.property_id))
        .bind(bind_opt_id(row.value_resource_id))
        .bind(bind_opt_id(row.value_annotation_id))
        .bind(&row.r#type)
        .bind(&row.lang)
        .bind(&row.value)
        .bind(&row.uri)
        .bind(row.is_public)
        .bind(bind_id(row.id))
        .execute(self.pool)
        .await?;
        Ok(DB::rows_affected(&done) > 0)
    }

    pub async fn delete(&self, id: ValueId) -> Result<bool, DbError> {
        let done = sqlx::query("DELETE FROM value WHERE id = ?")
            .bind(bind_id(id))
            .execute(self.pool)
            .await?;
        Ok(DB::rows_affected(&done) > 0)
    }

    /// Every value on a resource, in upstream's order.
    pub async fn list_for_resource(
        &self,
        resource_id: ResourceId,
    ) -> Result<Vec<ValueRow>, DbError> {
        let rows = sqlx::query("SELECT * FROM value WHERE resource_id = ? ORDER BY id")
            .bind(bind_id(resource_id))
            .fetch_all(self.pool)
            .await?;
        rows.iter().map(ValueRow::from_db_row::<DB>).collect()
    }

    /// Every value on a resource with one property, in upstream's order.
    pub async fn list_for_property(
        &self,
        resource_id: ResourceId,
        property_id: PropertyId,
    ) -> Result<Vec<ValueRow>, DbError> {
        let rows = sqlx::query(VALUES_OF_PROPERTY)
            .bind(bind_id(resource_id))
            .bind(bind_id(property_id))
            .fetch_all(self.pool)
            .await?;
        rows.iter().map(ValueRow::from_db_row::<DB>).collect()
    }

    /// The text each resource sorts by on one property, its smallest public
    /// value text, as `AbstractResourceEntityAdapter::sortQuery` orders a
    /// search by a property term. A resource with no such value is absent.
    pub async fn sort_texts(
        &self,
        property_id: PropertyId,
    ) -> Result<Vec<(ResourceId, String)>, DbError> {
        let rows = sqlx::query(
            "SELECT resource_id, MIN(value) AS sort_text FROM value \
             WHERE property_id = ? AND is_public = ? AND value IS NOT NULL \
             GROUP BY resource_id",
        )
        .bind(bind_id(property_id))
        .bind(true)
        .fetch_all(self.pool)
        .await?;
        rows.iter()
            .map(|row| Ok((DB::id(row, "resource_id")?, DB::text(row, "sort_text")?)))
            .collect()
    }

    /// Every non-empty value text of one property, by resource and then in value id order: the
    /// text `AbstractResourceEntityAdapter::sortQuery` concatenates per resource for
    /// `sort_by=<term>`. The caller drops the values its reader may not see.
    pub async fn sort_values(&self, property_id: PropertyId) -> Result<Vec<SortValue>, DbError> {
        let rows = sqlx::query(
            "SELECT resource_id, value, is_public FROM value \
             WHERE property_id = ? AND value IS NOT NULL AND value <> '' \
             ORDER BY resource_id, id",
        )
        .bind(bind_id(property_id))
        .fetch_all(self.pool)
        .await?;
        rows.iter()
            .map(|row| {
                Ok(SortValue {
                    resource_id: DB::id(row, "resource_id")?,
                    text: DB::text(row, "value")?,
                    is_public: DB::boolean(row, "is_public")?,
                })
            })
            .collect()
    }

    /// Values whose `value_resource_id` points at this resource.
    pub async fn list_pointing_at(
        &self,
        resource_id: ResourceId,
        paging: &Paging,
    ) -> Result<Vec<ValueRow>, DbError> {
        let mut statement = Statement::<DB>::new("SELECT * FROM value WHERE value_resource_id = ");
        statement.bind(bind_id(resource_id))?;
        statement.push(" ORDER BY id");
        push_paging(&mut statement, paging)?;
        let (sql, arguments) = statement.into_parts();
        let rows: Vec<DB::Row> = fetch_rows(sql, arguments, self.pool).await?;
        rows.iter().map(ValueRow::from_db_row::<DB>).collect()
    }
}

/// Insert one `value` row on this connection, so a caller can make it part of a transaction.
pub(crate) async fn insert_value<DB: Backend>(
    conn: &mut DB::Connection,
    new: &NewValue,
) -> Result<ValueId, DbError>
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: IntoArguments<DB>,
    for<'x> i64: Encode<'x, DB> + Type<DB>,
    for<'x> Option<i64>: Encode<'x, DB> + Type<DB>,
    for<'x> bool: Encode<'x, DB> + Type<DB>,
    for<'x> String: Encode<'x, DB> + Type<DB>,
    for<'x> Option<String>: Encode<'x, DB> + Type<DB>,
{
    // MariaDB reserves `VALUE`, so the table name after `INSERT INTO` must be quoted there.
    let table = DB::quote_identifier("value");
    let sql = format!(
        "INSERT INTO {table}
             (resource_id, property_id, value_resource_id, value_annotation_id, type, lang,
              value, uri, is_public)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)"
    );
    let query = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(bind_id(new.resource_id))
        .bind(bind_id(new.property_id))
        .bind(bind_opt_id(new.value_resource_id))
        .bind(bind_opt_id(new.value_annotation_id))
        .bind(&new.r#type)
        .bind(&new.lang)
        .bind(&new.value)
        .bind(&new.uri)
        .bind(new.is_public);
    Ok(ValueId::from(insert_id(query, conn).await?))
}

/// [`insert_value`] under the id `place` of a value this transaction deleted. Values are read in id
/// order, so the new one stands where the old one stood.
pub(crate) async fn insert_value_at<DB: Backend>(
    conn: &mut DB::Connection,
    place: ValueId,
    new: &NewValue,
) -> Result<(), DbError>
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: IntoArguments<DB>,
    for<'x> i64: Encode<'x, DB> + Type<DB>,
    for<'x> Option<i64>: Encode<'x, DB> + Type<DB>,
    for<'x> bool: Encode<'x, DB> + Type<DB>,
    for<'x> String: Encode<'x, DB> + Type<DB>,
    for<'x> Option<String>: Encode<'x, DB> + Type<DB>,
{
    let id = insert_value(conn, new).await?;
    sqlx::query("UPDATE value SET id = ? WHERE id = ?")
        .bind(bind_id(place))
        .bind(bind_id(id))
        .execute(conn)
        .await?;
    Ok(())
}

/// Delete every value on `resource_id` and on the annotation resources they carry, at any depth, on
/// this connection. Answers those annotation resources, for [`delete_annotations`]. A record that is
/// no annotation keeps its values, and so does a note of another record.
///
/// The values go by their ids, and no statement runs when there are none. MySQL and MariaDB lock the
/// place after the rows a delete by resource finds, even when it finds none, and the values of the
/// next new record go there: two creates would each wait for the other. The caller locks the
/// resource's row before its first read. Every insert of a value needs that lock too, so this read
/// finds each stored value and none joins after it.
async fn clear_values<DB: Backend>(
    conn: &mut DB::Connection,
    resource_id: ResourceId,
) -> Result<Vec<ResourceId>, DbError>
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: IntoArguments<DB>,
    for<'x> i64: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> Option<i64>: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> &'x str: Encode<'x, DB> + Type<DB> + ColumnIndex<DB::Row>,
{
    const IDS_PER_STATEMENT: usize = 500;
    let mut owners = HashSet::from([resource_id]);
    let mut notes: Vec<ResourceId> = Vec::new();
    let mut stored: Vec<ValueId> = Vec::new();
    let mut next = vec![resource_id];
    while !next.is_empty() {
        let mut named: Vec<ResourceId> = Vec::new();
        for ids in next.chunks(IDS_PER_STATEMENT) {
            let mut statement = Statement::<DB>::new(
                "SELECT id, value_annotation_id FROM value WHERE resource_id IN (",
            );
            push_ids(&mut statement, ids)?;
            statement.push(") ORDER BY id");
            let (sql, arguments) = statement.into_parts();
            let rows = sqlx::query_with::<DB, _>(sql, arguments)
                .fetch_all(&mut *conn)
                .await?;
            for row in &rows {
                stored.push(DB::id(row, "id")?);
                named.extend(DB::opt_id::<ResourceId>(row, "value_annotation_id")?);
            }
        }
        named.retain(|id| !owners.contains(id));
        next = own_notes::<DB>(&mut *conn, &owners, &named).await?;
        owners.extend(&next);
        notes.extend(&next);
    }
    for ids in stored.chunks(IDS_PER_STATEMENT) {
        let mut statement = Statement::<DB>::new("DELETE FROM value WHERE id IN (");
        push_ids(&mut statement, ids)?;
        statement.push(")");
        let (sql, arguments) = statement.into_parts();
        sqlx::query_with::<DB, _>(sql, arguments)
            .execute(&mut *conn)
            .await?;
    }
    Ok(notes)
}

/// Delete annotation resources that no value names any more.
async fn delete_annotations<DB: Backend>(
    conn: &mut DB::Connection,
    annotations: &[ResourceId],
) -> Result<(), DbError>
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: IntoArguments<DB>,
    for<'x> i64: Encode<'x, DB> + Type<DB>,
{
    for annotation in annotations {
        sqlx::query("DELETE FROM resource WHERE id = ?")
            .bind(bind_id(*annotation))
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}

/// Replace every value on a resource with `values` on the caller's connection: the old values go
/// with their annotation resources at any depth, and each new annotation is created.
pub(crate) async fn replace_values<DB: Backend>(
    conn: &mut DB::Connection,
    resource_id: ResourceId,
    values: &[ValueTree],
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
    let old_annotations = clear_values::<DB>(&mut *conn, resource_id).await?;
    let mut pending: Vec<(ResourceId, &[ValueTree])> = vec![(resource_id, values)];
    while let Some((owner, trees)) = pending.pop() {
        for tree in trees {
            let mut new = tree.content.on(owner);
            new.value_annotation_id = None;
            if let Some(annotation) = &tree.annotation {
                let made = insert_resource(
                    &mut *conn,
                    &annotation.resource,
                    resource_type::VALUE_ANNOTATION,
                )
                .await?;
                sqlx::query("INSERT INTO value_annotation (id) VALUES (?)")
                    .bind(bind_id(made.id))
                    .execute(&mut *conn)
                    .await?;
                new.value_annotation_id = Some(AnnotationId::from(u64::from(made.id)));
                pending.push((made.id, &annotation.values));
            }
            insert_value(&mut *conn, &new).await?;
        }
    }
    // Last, because on MySQL and MariaDB the delete of a resource locks the end of each table that
    // names resources, where the values and annotations of every other save go.
    delete_annotations::<DB>(&mut *conn, &old_annotations).await
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use crate::repos::bulk_reads::values_statement;
    use crate::repos::import_state::{DELETE_VALUES_FROM, TITLE_TEXT};
    use crate::repos::import_writes::delete_values_statement;
    use crate::repos::rewrites::retitle_statement;
    use crate::{migrate, open_memory};

    /// A database has no planner statistics unless someone runs `ANALYZE`, and without them SQLite
    /// is free to read every value of a property in the archive to find those of one resource.
    #[tokio::test]
    async fn the_values_of_a_resource_in_a_property_are_read_through_the_resource() {
        let pool = open_memory().await.expect("open in-memory database");
        migrate(&pool).await.expect("apply migrations");
        let title = PropertyId(1);
        let items: Vec<ItemId> = (1..=500).map(ItemId).collect();
        for (name, sql) in [
            ("list_for_property", VALUES_OF_PROPERTY.to_string()),
            ("write_title", TITLE_TEXT.to_string()),
            ("restore_values", DELETE_VALUES_FROM.to_string()),
            ("retitle", retitle_statement::<Sqlite>()),
            (
                "delete_values",
                delete_values_statement::<Sqlite>(ResourceId(1), Some(&[title]))
                    .unwrap()
                    .sql()
                    .to_string(),
            ),
            (
                "bulk values, one property",
                values_statement::<Sqlite>(&items, &[title])
                    .unwrap()
                    .sql()
                    .to_string(),
            ),
            (
                "bulk values, three properties",
                values_statement::<Sqlite>(&items, &[title, PropertyId(2), PropertyId(3)])
                    .unwrap()
                    .sql()
                    .to_string(),
            ),
        ] {
            // The plan does not depend on what is bound, so nothing is.
            let rows = sqlx::query(sqlx::AssertSqlSafe(format!("EXPLAIN QUERY PLAN {sql}")))
                .fetch_all(&pool)
                .await
                .unwrap();
            let plan: Vec<String> = rows
                .iter()
                .map(|row| Sqlite::text(row, "detail").unwrap())
                .collect();
            assert!(
                plan.iter()
                    .any(|step| step.contains("INDEX ix_value_resource_id (resource_id=?)")),
                "{name}: {plan:#?}"
            );
            assert!(
                !plan
                    .iter()
                    .any(|step| step.contains("ix_value_property_id")),
                "{name}: {plan:#?}"
            );
        }
    }
}
