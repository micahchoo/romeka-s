//! Bulk value rewrites: the census of a scope's text values, promoting tags into a term list, and
//! merging spellings.
//!
//! The caller decides which values change (it checks permissions and plans the merge); this
//! repository reads the rows that decision needs and writes it in one transaction, so a failing
//! row leaves no list, value or template row half changed. Each statement re-checks the type it
//! expects, so a value another writer changed after the read is left as that writer left it.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde_json::Value;
use sqlx::{ColumnIndex, Decode, Encode, Executor, IntoArguments, Pool, Sqlite, Transaction, Type};

use super::import_writes::ImportWrites;
use super::item_history::{images_before, record_each};
use super::media_item::{Rows, push_item_seen};
use super::resource_reads::push_visibility;
use super::resources::touch_modified;
use super::revisions::{count_save, count_template_change};
use super::run_again::Runs;
use super::value_visibility::title_property;
use super::{MediaVisibility, bind_id, bind_opt_id, insert_id, json_text, new_id};
use crate::DbError;
use crate::backend::Backend;
use crate::ids::{CustomVocabId, ItemId, ItemSetId, PropertyId, ResourceId, TemplateId, UserId};
use crate::rows::{
    Counted, HistoryStamp, ImportResource, MergeWrite, PromoteList, PromoteWrite,
    PublicationTarget, Saver, TextValueRow, ValueRow, resource_type,
};
use crate::time;

/// How many records a merge reads the values of in one statement. Read for each record and each
/// file, they would be most of the statements under the write lock.
const RECORDS_PER_READ: usize = 200;

/// Bulk rewrites over `value`.
pub struct ValueRewriteRepo<'a, DB: Backend = Sqlite> {
    pool: &'a Pool<DB>,
}

impl<'a, DB: Backend> ValueRewriteRepo<'a, DB>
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

    /// Every text value of this type on an item, item set or media, optionally of one property,
    /// that `visibility` sees, in value id order. A URI or resource value of the type is not text and is left out.
    pub async fn text_values(
        &self,
        of_type: &str,
        property: Option<PropertyId>,
        visibility: MediaVisibility,
    ) -> Result<Vec<TextValueRow>, DbError> {
        let mut sql = format!(
            "SELECT v.id, v.resource_id, v.property_id, v.type, v.lang, v.value, v.is_public,
                    v.value_annotation_id, r.resource_type, r.owner_id,
                    r.is_public AS resource_is_public, r.resource_template_id
             FROM {} v JOIN resource r ON r.id = v.resource_id
             WHERE v.type = ? AND (? IS NULL OR v.property_id = ?)
               AND v.value IS NOT NULL AND v.uri IS NULL AND v.value_resource_id IS NULL
               AND r.resource_type IN (?, ?, ?)",
            DB::quote_identifier("value")
        );
        let mut binds = Vec::new();
        push_visibility(&mut sql, &mut binds, visibility, "r");
        push_item_seen(&mut sql, &mut binds, visibility, "r", Rows::List);
        sql.push_str(" ORDER BY v.id");
        let property = bind_opt_id(property);
        let mut query = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(of_type)
            .bind(property)
            .bind(property)
            .bind(resource_type::ITEM)
            .bind(resource_type::ITEM_SET)
            .bind(resource_type::MEDIA);
        for bind in binds {
            query = query.bind(bind);
        }
        let rows = query.fetch_all(self.pool).await?;
        rows.iter().map(TextValueRow::from_db_row::<DB>).collect()
    }

    /// Write one promotion and return the list's id. Each item it retypes a value of gains a
    /// history entry under `stamp`.
    pub async fn promote(
        &self,
        write: &PromoteWrite,
        stamp: &HistoryStamp,
    ) -> Result<CustomVocabId, DbError> {
        // By id, so two writes take their row locks in one order.
        let records: BTreeSet<_> = write.resources.iter().copied().collect();
        let mut tx = self.begin_locked(records.iter()).await?;
        let before = images_before::<DB>(&mut tx, &write.resources).await?;
        let list = match &write.list {
            PromoteList::Create(new) => {
                let query = sqlx::query(
                    "INSERT INTO custom_vocab (item_set_id, owner_id, label, lang, terms, uris)
                     VALUES (?, ?, ?, ?, ?, ?)",
                )
                .bind(bind_opt_id(new.item_set_id))
                .bind(bind_opt_id(new.owner_id))
                .bind(&new.label)
                .bind(&new.lang)
                .bind(new.terms.as_ref().map(json_text).transpose()?)
                .bind(new.uris.as_ref().map(json_text).transpose()?);
                CustomVocabId::from(insert_id(query, &mut *tx).await?)
            }
            PromoteList::Terms(id, terms) => {
                if let Some(read) = &write.terms_read {
                    check_terms::<DB>(&mut tx, *id, read.as_ref()).await?;
                }
                set_terms(&mut tx, *id, terms, stamp.user).await?;
                *id
            }
        };
        let name = format!("customvocab:{list}");
        let retype = format!(
            "UPDATE {} SET type = ? WHERE id = ? AND type = ?",
            DB::quote_identifier("value")
        );
        for value in &write.values {
            sqlx::query(sqlx::AssertSqlSafe(retype.as_str()))
                .bind(&name)
                .bind(bind_id(*value))
                .bind(&write.from_type)
                .execute(&mut *tx)
                .await?;
        }
        for template in &write.templates {
            offer_on_row(
                &mut tx,
                *template,
                write.property,
                &name,
                &write.unrestricted,
                stamp.user,
            )
            .await?;
        }
        record_each::<DB>(&mut tx, &before, stamp).await?;
        touch_modified::<DB>(&mut tx, &write.resources).await?;
        tx.commit().await?;
        Ok(list)
    }

    /// Write one merge with its search rows. Each item it changes gains a history entry under
    /// `stamp`.
    pub async fn merge(&self, write: &MergeWrite, stamp: &HistoryStamp) -> Result<(), DbError> {
        let table = DB::quote_identifier("value");
        // By id, so two merges take their row locks in one order.
        let mut indexed: BTreeMap<_, _> = write.resources.iter().map(|t| (t.id(), *t)).collect();
        for item in self.items_of_media(&write.resources).await? {
            indexed.insert(item.as_resource(), ImportResource::Item(item));
        }
        let mut tx = self.begin_locked(indexed.keys()).await?;
        let resources: Vec<_> = write.resources.iter().map(|target| target.id()).collect();
        let changing: Vec<_> = write.rewrite.iter().chain(&write.delete).copied().collect();
        let mut touched: HashMap<ResourceId, Vec<ValueRow>> = HashMap::new();
        for value in ImportWrites::<DB>::new(&mut tx)
            .values_where("id", &changing)
            .await?
        {
            touched.entry(value.resource_id).or_default().push(value);
        }
        if let (Some((list, _)), Some(read)) = (&write.list_terms, &write.terms_read) {
            check_terms::<DB>(&mut tx, *list, read.as_ref()).await?;
        }
        let rewrite = format!("UPDATE {table} SET value = ? WHERE id = ? AND type = ?");
        for value in &write.rewrite {
            sqlx::query(sqlx::AssertSqlSafe(rewrite.as_str()))
                .bind(&write.to)
                .bind(bind_id(*value))
                .bind(&write.of_type)
                .execute(&mut *tx)
                .await?;
        }
        let delete = format!("DELETE FROM {table} WHERE id = ? AND type = ?");
        for value in &write.delete {
            sqlx::query(sqlx::AssertSqlSafe(delete.as_str()))
                .bind(bind_id(*value))
                .bind(&write.of_type)
                .execute(&mut *tx)
                .await?;
        }
        if let Some((list, terms)) = &write.list_terms {
            set_terms(&mut tx, *list, terms, stamp.user).await?;
        }
        if let Some((list, states)) = &write.list_states {
            let column = PublicationTarget::TermList(*list).column();
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE romeka_publication SET terms = ? WHERE {column} = ?"
            )))
            .bind(json_text(states)?)
            .bind(bind_id(*list))
            .execute(&mut *tx)
            .await?;
        }
        retitle::<DB>(&mut tx, &resources, write.default_title_property).await?;
        // The search rows commit with the values: a merge that stops leaves neither.
        let mut writes = ImportWrites::<DB>::new(&mut tx);
        let indexed: Vec<_> = indexed.into_values().collect();
        for targets in indexed.chunks(RECORDS_PER_READ) {
            let mut read = writes.values_for_rows(targets).await?;
            for target in targets {
                if let ImportResource::Item(item) = target
                    && let Some(old) = touched.remove(&target.id())
                {
                    let new = read.get(&target.id()).map_or(&[][..], Vec::as_slice);
                    writes.record_values(*item, old, new, stamp).await?;
                }
                writes.index_row_from(*target, &mut read).await?;
            }
        }
        tx.commit().await?;
        Ok(())
    }

    /// Begin a transaction with every one of `records` locked. A save that links two of them can
    /// hold one and wait for another; the engine then ends one of the two writes, and a rewrite
    /// that holds only locks begins again.
    async fn begin_locked(
        &self,
        records: impl Iterator<Item = &ResourceId> + Clone,
    ) -> Result<Transaction<'a, DB>, DbError> {
        let mut runs = Runs::default();
        loop {
            let mut tx = self.pool.begin_with(DB::begin_write()).await?;
            match lock_resources::<DB>(&mut tx, records.clone()).await {
                Ok(()) => return Ok(tx),
                Err(error) => {
                    // The locks it holds go before the wait.
                    drop(tx);
                    runs.again(error).await?;
                }
            }
        }
    }

    /// The items whose search rows hold the text of the media among `resources`. Read before the
    /// write lock: a media never moves to another item.
    async fn items_of_media(&self, resources: &[ImportResource]) -> Result<Vec<ItemId>, DbError> {
        let mut items = Vec::new();
        for target in resources {
            let ImportResource::Media(media) = target else {
                continue;
            };
            let item: Option<i64> = sqlx::query_scalar("SELECT item_id FROM media WHERE id = ?")
                .bind(bind_id(*media))
                .fetch_optional(self.pool)
                .await?;
            items.extend(item.map(new_id).transpose()?.map(ItemId));
        }
        Ok(items)
    }
}

/// Lock each resource's row, before the first plain read: MySQL and MariaDB answer every plain read
/// of a transaction as of its first one, so a save that ends between that read and a later lock
/// would be missing from the history and the search rows. SQLite holds its one lock already.
pub(super) async fn lock_resources<DB: Backend>(
    conn: &mut DB::Connection,
    resources: impl Iterator<Item = &ResourceId>,
) -> Result<(), DbError>
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: IntoArguments<DB>,
    for<'x> i64: Encode<'x, DB> + Type<DB>,
{
    if DB::for_update().is_empty() {
        return Ok(());
    }
    let sql = format!("SELECT id FROM resource WHERE id = ?{}", DB::for_update());
    for resource in resources {
        sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
            .bind(bind_id(*resource))
            .fetch_optional(&mut *conn)
            .await?;
    }
    Ok(())
}

/// Whether one of `touched` is not in `locked`, which then takes them all for the next run. Never on
/// SQLite, which holds its one lock.
pub(super) fn misses_a_lock<DB: Backend>(
    locked: &mut BTreeSet<ResourceId>,
    touched: &[ResourceId],
) -> bool {
    let known = locked.len();
    locked.extend(touched);
    !DB::for_update().is_empty() && locked.len() > known
}

/// Lock an item set's own row, which an item that joins the set waits for. Without it a member could
/// join between the read of the members and the delete of the set, and leave with no history entry.
pub(super) async fn lock_item_set<DB: Backend>(
    conn: &mut DB::Connection,
    set: ItemSetId,
) -> Result<(), DbError>
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: IntoArguments<DB>,
    for<'x> i64: Encode<'x, DB> + Type<DB>,
{
    if DB::for_update().is_empty() {
        return Ok(());
    }
    let sql = format!("SELECT id FROM item_set WHERE id = ?{}", DB::for_update());
    sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(bind_id(set))
        .fetch_optional(&mut *conn)
        .await?;
    Ok(())
}

/// `ResourceTitleHydrator` and `updateTimestamps`: each resource's title becomes the first non-empty
/// text of its title property, or of `default_title_property` when its template names none, and its
/// `modified` moves to now.
async fn retitle<DB: Backend>(
    conn: &mut DB::Connection,
    resources: &[ResourceId],
    default_title_property: Option<PropertyId>,
) -> Result<(), DbError>
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: IntoArguments<DB>,
    for<'x> i64: Encode<'x, DB> + Type<DB>,
    for<'x> Option<i64>: Encode<'x, DB> + Type<DB>,
    for<'x> String: Encode<'x, DB> + Type<DB>,
{
    let sql = retitle_statement::<DB>();
    let now = time::format(time::now());
    for resource in resources {
        sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
            .bind(bind_opt_id(default_title_property))
            .bind(now.clone())
            .bind(bind_id(*resource))
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}

/// The first text of the title property of the alias `resource`, among the values `v` that `kept`
/// keeps. The plus signs keep SQLite on the index of the resource.
pub(super) fn first_title(resource: &str, kept: &str) -> String {
    format!(
        "(SELECT v.value FROM value v WHERE v.resource_id = {resource}.id{kept} \
         AND +v.property_id = {} AND v.value IS NOT NULL AND v.value <> '' \
         AND v.value_resource_id IS NULL ORDER BY v.id LIMIT 1)",
        title_property(resource)
    )
}

/// Title every resource that uses `template` by the title property it names now, and write the
/// title of their index rows. Two statements for any number of resources. `modified` stays, as
/// upstream's `Module::refreshResourceTemplateResourceTitles` leaves it: no value changed.
pub(super) async fn retitle_users_of<DB: Backend>(
    conn: &mut DB::Connection,
    template: TemplateId,
) -> Result<(), DbError>
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: IntoArguments<DB>,
    for<'x> i64: Encode<'x, DB> + Type<DB>,
{
    let stored = format!(
        "UPDATE resource SET title = {} WHERE resource_template_id = ?",
        first_title("resource", "")
    );
    let indexed = format!(
        "UPDATE fulltext_search SET title = \
         (SELECT {} FROM resource r WHERE r.id = fulltext_search.id) \
         WHERE resource IN ('items', 'item_sets', 'media') \
         AND id IN (SELECT id FROM resource WHERE resource_template_id = ?)",
        first_title("r", " AND +v.is_public = 1")
    );
    for sql in [stored, indexed] {
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(bind_id(template))
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}

/// The plus sign keeps SQLite on the index of the resource: without `ANALYZE` it takes the index
/// of the property, and reads every title for each resource.
pub(super) fn retitle_statement<DB: Backend>() -> String {
    let table = DB::quote_identifier("value");
    format!(
        "UPDATE resource SET title = (
             SELECT v.value FROM {table} v
             WHERE v.resource_id = resource.id
               AND +v.property_id = COALESCE(
                   (SELECT t.title_property_id FROM resource_template t
                    WHERE t.id = resource.resource_template_id), ?)
               AND v.value IS NOT NULL AND v.value <> '' AND v.value_resource_id IS NULL
             ORDER BY v.id LIMIT 1),
             modified = ?
         WHERE id = ?"
    )
}

/// Lock the list's row and refuse with [`DbError::Conflict`] when its `terms` are not `read`.
async fn check_terms<DB: Backend>(
    conn: &mut DB::Connection,
    list: CustomVocabId,
    read: Option<&Value>,
) -> Result<(), DbError>
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: IntoArguments<DB>,
    usize: ColumnIndex<DB::Row>,
    for<'x> i64: Encode<'x, DB> + Type<DB>,
{
    let sql = format!(
        "SELECT terms FROM custom_vocab WHERE id = ?{}",
        DB::for_update()
    );
    let row = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(bind_id(list))
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(DbError::Conflict("the term list is gone"))?;
    if DB::opt_json(&row, "terms")?.as_ref() != read {
        return Err(DbError::Conflict("the term list changed"));
    }
    Ok(())
}

async fn set_terms<DB: Backend>(
    conn: &mut DB::Connection,
    list: CustomVocabId,
    terms: &Value,
    user: Option<UserId>,
) -> Result<(), DbError>
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: IntoArguments<DB>,
    for<'x> i64: Encode<'x, DB> + Type<DB>,
    for<'x> Option<i64>: Encode<'x, DB> + Type<DB>,
    for<'x> String: Encode<'x, DB> + Type<DB>,
    for<'x> &'x str: Encode<'x, DB> + Type<DB>,
{
    sqlx::query("UPDATE custom_vocab SET terms = ? WHERE id = ?")
        .bind(json_text(terms)?)
        .bind(bind_id(list))
        .execute(&mut *conn)
        .await?;
    let saver = Saver {
        user,
        replaces: None,
    };
    count_save::<DB>(conn, Counted::TermList(list), None, saver).await
}

/// The template's row for `property` comes to offer `name`. A row with no data types offered
/// `unrestricted`, so it keeps those beside the list; a template with no row gets one, last.
async fn offer_on_row<DB: Backend>(
    conn: &mut DB::Connection,
    template: TemplateId,
    property: PropertyId,
    name: &str,
    unrestricted: &[String],
    user: Option<UserId>,
) -> Result<(), DbError>
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: IntoArguments<DB>,
    usize: ColumnIndex<DB::Row>,
    for<'x> i64: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> Option<i64>: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> String: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> Option<String>: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> Vec<u8>: Decode<'x, DB> + Type<DB>,
    for<'x> Option<Vec<u8>>: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> &'x str: Encode<'x, DB> + Type<DB> + ColumnIndex<DB::Row>,
    for<'x> bool: Encode<'x, DB> + Type<DB>,
{
    let row = sqlx::query(
        "SELECT id, data_type FROM resource_template_property
         WHERE resource_template_id = ? AND property_id = ?",
    )
    .bind(bind_id(template))
    .bind(bind_id(property))
    .fetch_optional(&mut *conn)
    .await?;
    if let Some(row) = row {
        let mut offered =
            DB::opt_string_list(&row, "data_type")?.unwrap_or_else(|| unrestricted.to_vec());
        if offered.iter().any(|offer| offer == name) {
            return Ok(());
        }
        count_template_change::<DB>(&mut *conn, template, user).await?;
        offered.push(name.to_string());
        sqlx::query("UPDATE resource_template_property SET data_type = ? WHERE id = ?")
            .bind(json_text(&Value::from(offered))?)
            .bind(DB::int(&row, "id")?)
            .execute(&mut *conn)
            .await?;
        return Ok(());
    }
    count_template_change::<DB>(&mut *conn, template, user).await?;
    let last = sqlx::query(
        "SELECT MAX(position) AS last FROM resource_template_property
         WHERE resource_template_id = ?",
    )
    .bind(bind_id(template))
    .fetch_one(&mut *conn)
    .await?;
    let position = DB::opt_int(&last, "last")?.unwrap_or(0) + 1;
    sqlx::query(
        "INSERT INTO resource_template_property
             (resource_template_id, property_id, alternate_label, alternate_comment, position,
              data_type, is_required, is_private, default_lang)
         VALUES (?, ?, NULL, NULL, ?, ?, ?, ?, NULL)",
    )
    .bind(bind_id(template))
    .bind(bind_id(property))
    .bind(position)
    .bind(json_text(&Value::from(vec![name.to_string()]))?)
    .bind(false)
    .bind(false)
    .execute(&mut *conn)
    .await?;
    Ok(())
}
