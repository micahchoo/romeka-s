//! `resource_template` and `resource_template_property` repositories.
//!
//! A template lists properties with a position and a data type list. The list is `json_array` in
//! the schema, so it round-trips as JSON text. Deleting a template deletes its property rows first:
//! `resource_template_property.resource_template_id` has no database delete action, while resources
//! that used the template keep their rows and lose the reference (`resource.resource_template_id`
//! is `ON DELETE SET NULL`).

use sqlx::{ColumnIndex, Decode, Encode, Executor, IntoArguments, Pool, Sqlite, Type};

use super::revisions::count_save;
use super::rewrites::retitle_users_of;
use super::run_again::{CHANGED, Runs};
use super::{bind_id, bind_opt_id, insert_id};
use crate::DbError;
use crate::backend::Backend;
use crate::ids::{TemplateId, TemplatePropertyId};
use crate::rows::{
    Counted, ListedProperty, NewTemplate, NewTemplateProperty, Saver, TemplatePropertyRow,
    TemplateRow,
};

/// `resource_template` rows.
pub struct TemplateRepo<'a, DB: Backend = Sqlite> {
    pool: &'a Pool<DB>,
}

impl<'a, DB: Backend> TemplateRepo<'a, DB>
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

    pub async fn create(&self, new: &NewTemplate) -> Result<TemplateRow, DbError> {
        let mut conn = self.pool.acquire().await?;
        Self::insert(&mut conn, new).await
    }

    /// Create a template with its properties, in order. A failure stores neither.
    pub async fn create_whole(
        &self,
        new: &NewTemplate,
        properties: &[ListedProperty],
    ) -> Result<TemplateRow, DbError> {
        let mut runs = Runs::default();
        loop {
            match self.create_once(new, properties).await {
                Err(error) => runs.again(error).await?,
                done => return done,
            }
        }
    }

    async fn create_once(
        &self,
        new: &NewTemplate,
        properties: &[ListedProperty],
    ) -> Result<TemplateRow, DbError> {
        let mut tx = self.pool.begin_with(DB::begin_write()).await?;
        let row = Self::insert(&mut tx, new).await?;
        for (position, listed) in (1..).zip(properties) {
            Self::insert_property(&mut tx, &listed.on(row.id, position)).await?;
        }
        tx.commit().await?;
        Ok(row)
    }

    /// Store an update of a template whole, or nothing of it, with its properties in order unless
    /// `properties` is `None`. False when the template is gone. One that changed since the update
    /// `read` it is [`DbError::Conflict`], and one that is not what `saver` replaces is
    /// [`DbError::Stale`].
    pub async fn save(
        &self,
        read: &TemplateRow,
        row: &TemplateRow,
        properties: Option<&[ListedProperty]>,
        saver: Saver,
    ) -> Result<bool, DbError> {
        let mut runs = Runs::default();
        loop {
            match self.save_once(read, row, properties, saver).await {
                Err(error) => runs.again(error).await?,
                done => return done,
            }
        }
    }

    async fn save_once(
        &self,
        read: &TemplateRow,
        row: &TemplateRow,
        properties: Option<&[ListedProperty]>,
        saver: Saver,
    ) -> Result<bool, DbError> {
        let mut tx = self.pool.begin_with(DB::begin_write()).await?;
        let lock = format!(
            "SELECT * FROM resource_template WHERE id = ?{}",
            DB::for_update()
        );
        let now = sqlx::query(sqlx::AssertSqlSafe(lock))
            .bind(bind_id(row.id))
            .fetch_optional(&mut *tx)
            .await?;
        let Some(now) = now else {
            tx.rollback().await?;
            return Ok(false);
        };
        count_save::<DB>(&mut tx, Counted::Template(row.id), None, saver).await?;
        if TemplateRow::from_db_row::<DB>(&now)? != *read {
            tx.rollback().await?;
            return Err(CHANGED);
        }
        Self::write(&mut tx, row).await?;
        if let Some(properties) = properties {
            Self::put_properties(&mut tx, row.id, properties).await?;
        }
        tx.commit().await?;
        Ok(true)
    }

    /// Give a template these properties and no others. The row of a property that stays keeps its
    /// id.
    async fn put_properties(
        conn: &mut DB::Connection,
        template: TemplateId,
        properties: &[ListedProperty],
    ) -> Result<(), DbError> {
        let stored = Self::properties_on(&mut *conn, template).await?;
        for (position, listed) in (1..).zip(properties) {
            let new = listed.on(template, position);
            match stored.iter().find(|row| row.property_id == new.property_id) {
                Some(row) => {
                    Self::write_property(&mut *conn, &new.stored_as(row.id)).await?;
                }
                None => {
                    Self::insert_property(&mut *conn, &new).await?;
                }
            }
        }
        for row in stored {
            if !properties
                .iter()
                .any(|kept| kept.property_id == row.property_id)
            {
                Self::remove_property(&mut *conn, row.id).await?;
            }
        }
        Ok(())
    }

    /// Insert a template on the caller's connection, so it can join a larger transaction.
    pub(crate) async fn insert(
        conn: &mut DB::Connection,
        new: &NewTemplate,
    ) -> Result<TemplateRow, DbError> {
        let query = sqlx::query(
            "INSERT INTO resource_template
                 (owner_id, resource_class_id, title_property_id, description_property_id, label)
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(bind_opt_id(new.owner_id))
        .bind(bind_opt_id(new.resource_class_id))
        .bind(bind_opt_id(new.title_property_id))
        .bind(bind_opt_id(new.description_property_id))
        .bind(&new.label);
        let id = insert_id(query, &mut *conn).await?;
        Ok(TemplateRow {
            id: TemplateId::from(id),
            owner_id: new.owner_id,
            resource_class_id: new.resource_class_id,
            title_property_id: new.title_property_id,
            description_property_id: new.description_property_id,
            label: new.label.clone(),
        })
    }

    pub async fn get(&self, id: TemplateId) -> Result<Option<TemplateRow>, DbError> {
        let row = sqlx::query("SELECT * FROM resource_template WHERE id = ?")
            .bind(bind_id(id))
            .fetch_optional(self.pool)
            .await?;
        row.as_ref().map(TemplateRow::from_db_row::<DB>).transpose()
    }

    /// The template with this label. The comparison follows the column's collation, as upstream's
    /// unique key does.
    pub async fn find_by_label(&self, label: &str) -> Result<Option<TemplateRow>, DbError> {
        let row = sqlx::query("SELECT * FROM resource_template WHERE label = ?")
            .bind(label)
            .fetch_optional(self.pool)
            .await?;
        row.as_ref().map(TemplateRow::from_db_row::<DB>).transpose()
    }

    /// Write the template's columns. When its title property changes, the title of every resource
    /// that uses it changes in the same transaction
    /// (`Module::refreshResourceTemplateResourceTitles`).
    pub async fn update(&self, row: &TemplateRow) -> Result<bool, DbError> {
        let mut tx = self.pool.begin_with(DB::begin_write()).await?;
        let found = Self::write(&mut tx, row).await?;
        tx.commit().await?;
        Ok(found)
    }

    async fn write(conn: &mut DB::Connection, row: &TemplateRow) -> Result<bool, DbError> {
        let sql = format!(
            "SELECT title_property_id FROM resource_template WHERE id = ?{}",
            DB::for_update()
        );
        let before: Option<Option<i64>> = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(bind_id(row.id))
            .fetch_optional(&mut *conn)
            .await?;
        let done = sqlx::query(
            "UPDATE resource_template
             SET owner_id = ?, resource_class_id = ?, title_property_id = ?,
                 description_property_id = ?, label = ?
             WHERE id = ?",
        )
        .bind(bind_opt_id(row.owner_id))
        .bind(bind_opt_id(row.resource_class_id))
        .bind(bind_opt_id(row.title_property_id))
        .bind(bind_opt_id(row.description_property_id))
        .bind(&row.label)
        .bind(bind_id(row.id))
        .execute(&mut *conn)
        .await?;
        if before.is_some_and(|before| before != bind_opt_id(row.title_property_id)) {
            retitle_users_of::<DB>(&mut *conn, row.id).await?;
        }
        Ok(DB::rows_affected(&done) > 0)
    }

    /// Delete a template. The resources that used it are titled by `dcterms:title` afterwards.
    pub async fn delete(&self, id: TemplateId) -> Result<bool, DbError> {
        let mut tx = self.pool.begin_with(DB::begin_write()).await?;
        let untitled = sqlx::query(
            "UPDATE resource_template SET title_property_id = NULL
             WHERE id = ? AND title_property_id IS NOT NULL",
        )
        .bind(bind_id(id))
        .execute(&mut *tx)
        .await?;
        if DB::rows_affected(&untitled) > 0 {
            retitle_users_of::<DB>(&mut tx, id).await?;
        }
        sqlx::query("DELETE FROM resource_template_property WHERE resource_template_id = ?")
            .bind(bind_id(id))
            .execute(&mut *tx)
            .await?;
        let done = sqlx::query("DELETE FROM resource_template WHERE id = ?")
            .bind(bind_id(id))
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(DB::rows_affected(&done) > 0)
    }

    pub async fn list(&self) -> Result<Vec<TemplateRow>, DbError> {
        let rows = sqlx::query("SELECT * FROM resource_template ORDER BY id")
            .fetch_all(self.pool)
            .await?;
        rows.iter().map(TemplateRow::from_db_row::<DB>).collect()
    }

    /// Add a property to a template. The pair (template, property) is unique.
    pub async fn add_property(
        &self,
        new: &NewTemplateProperty,
    ) -> Result<TemplatePropertyRow, DbError> {
        let mut conn = self.pool.acquire().await?;
        Self::insert_property(&mut conn, new).await
    }

    /// [`Self::add_property`] on the caller's connection, so it can join a larger transaction.
    pub(crate) async fn insert_property(
        conn: &mut DB::Connection,
        new: &NewTemplateProperty,
    ) -> Result<TemplatePropertyRow, DbError> {
        let query = sqlx::query(
            "INSERT INTO resource_template_property
                 (resource_template_id, property_id, alternate_label, alternate_comment, position,
                  data_type, is_required, is_private, default_lang)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(bind_id(new.resource_template_id))
        .bind(bind_id(new.property_id))
        .bind(&new.alternate_label)
        .bind(&new.alternate_comment)
        .bind(new.position)
        .bind(database_json(&new.data_type)?)
        .bind(new.is_required)
        .bind(new.is_private)
        .bind(&new.default_lang);
        let id = insert_id(query, &mut *conn).await?;
        Ok(TemplatePropertyRow {
            id: TemplatePropertyId::from(id),
            resource_template_id: new.resource_template_id,
            property_id: new.property_id,
            alternate_label: new.alternate_label.clone(),
            alternate_comment: new.alternate_comment.clone(),
            position: new.position,
            data_type: new.data_type.clone(),
            is_required: new.is_required,
            is_private: new.is_private,
            default_lang: new.default_lang.clone(),
        })
    }

    /// The template's properties, ordered as upstream orders them
    /// (`@OrderBy({"position" = "ASC"})`): MySQL sorts NULL first ascending, so an unpositioned
    /// property leads.
    pub async fn list_properties(
        &self,
        template_id: TemplateId,
    ) -> Result<Vec<TemplatePropertyRow>, DbError> {
        let mut conn = self.pool.acquire().await?;
        Self::properties_on(&mut conn, template_id).await
    }

    async fn properties_on(
        conn: &mut DB::Connection,
        template_id: TemplateId,
    ) -> Result<Vec<TemplatePropertyRow>, DbError> {
        let rows = sqlx::query(
            "SELECT * FROM resource_template_property
             WHERE resource_template_id = ?
             ORDER BY position, id",
        )
        .bind(bind_id(template_id))
        .fetch_all(conn)
        .await?;
        rows.iter()
            .map(TemplatePropertyRow::from_db_row::<DB>)
            .collect()
    }

    pub async fn update_property(&self, row: &TemplatePropertyRow) -> Result<bool, DbError> {
        let mut conn = self.pool.acquire().await?;
        Self::write_property(&mut conn, row).await
    }

    async fn write_property(
        conn: &mut DB::Connection,
        row: &TemplatePropertyRow,
    ) -> Result<bool, DbError> {
        let done = sqlx::query(
            "UPDATE resource_template_property
             SET resource_template_id = ?, property_id = ?, alternate_label = ?,
                 alternate_comment = ?, position = ?, data_type = ?, is_required = ?,
                 is_private = ?, default_lang = ?
             WHERE id = ?",
        )
        .bind(bind_id(row.resource_template_id))
        .bind(bind_id(row.property_id))
        .bind(&row.alternate_label)
        .bind(&row.alternate_comment)
        .bind(row.position)
        .bind(database_json(&row.data_type)?)
        .bind(row.is_required)
        .bind(row.is_private)
        .bind(&row.default_lang)
        .bind(bind_id(row.id))
        .execute(conn)
        .await?;
        Ok(DB::rows_affected(&done) > 0)
    }

    pub async fn delete_property(&self, id: TemplatePropertyId) -> Result<bool, DbError> {
        let mut conn = self.pool.acquire().await?;
        Self::remove_property(&mut conn, id).await
    }

    async fn remove_property(
        conn: &mut DB::Connection,
        id: TemplatePropertyId,
    ) -> Result<bool, DbError> {
        let done = sqlx::query("DELETE FROM resource_template_property WHERE id = ?")
            .bind(bind_id(id))
            .execute(conn)
            .await?;
        Ok(DB::rows_affected(&done) > 0)
    }
}

fn database_json(data_type: &Option<Vec<String>>) -> Result<Option<String>, DbError> {
    data_type
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|error| DbError::Column {
            column: "data_type",
            reason: format!("cannot store as JSON: {error}"),
        })
}
