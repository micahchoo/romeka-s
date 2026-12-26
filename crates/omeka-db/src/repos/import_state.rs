//! The before-image of a resource an import changes, and the restore that puts it back
//! (`docs/import-v2.md`, "Lifecycle and the ledger", "Undo").
//!
//! A restore writes the image's state over what is there now. It never makes a media again: a
//! media the image lists that is gone since stays gone, and a media the image does not list (one
//! the import added) is left for undo to delete. A value, set, site, template, class or owner the
//! image names that is gone since is skipped, as the database cascade would have removed it.
//!
//! A value and a note that already are what the image says stay the rows they are. So a note no
//! change touched keeps every detail, also under an image of an older version, which holds none.

use std::collections::HashMap;

use chrono::NaiveDateTime;
use sqlx::{ColumnIndex, Decode, Encode, Executor, IntoArguments, Type};

use super::import_writes::ImportWrites;
use super::relations::push_ids;
use super::resources::{insert_resource, update_resource_columns};
use super::value_visibility::title_property;
use super::values::insert_value;
use super::{Statement, bind_id, new_id};
use crate::DbError;
use crate::backend::Backend;
use crate::ids::{AnnotationId, ItemId, ItemSetId, MediaId, ResourceId};
use crate::rows::{
    BeforeImage, ImageMemberships, ImageNote, ImageValue, ImportResource, NewResource, NoteDetails,
    ResourceRow, ValueContent, ValueRow, resource_type,
};
use crate::time;

/// The values of one resource from one id on. The plus sign keeps SQLite on the index of the
/// resource, as in [`TITLE_TEXT`].
pub(super) const DELETE_VALUES_FROM: &str = "DELETE FROM value WHERE resource_id = ? AND +id >= ?";

/// The first text of one resource in one property. The plus sign keeps SQLite on the index of the
/// resource: without `ANALYZE` it takes the index of the property, and reads every title.
pub(super) const TITLE_TEXT: &str = "SELECT value FROM value
     WHERE resource_id = ? AND +property_id = ? AND type NOT LIKE 'resource%'
       AND value IS NOT NULL AND value <> ''
     ORDER BY id LIMIT 1";

impl<'t, DB: Backend> ImportWrites<'t, DB>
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
    /// The resource's stored state, or `None` when no resource of that kind has the id.
    pub async fn before_image(
        &mut self,
        target: ImportResource,
    ) -> Result<Option<BeforeImage>, DbError> {
        let Some(row) = self.resource_row(target.id()).await? else {
            return Ok(None);
        };
        if row.resource_type != kind_of(target) {
            return Ok(None);
        }
        let memberships = match target {
            ImportResource::Item(id) => ImageMemberships::Item {
                item_sets: self.ids("SELECT item_set_id FROM item_item_set WHERE item_id = ? ORDER BY item_set_id", id.0).await?,
                sites: self.ids("SELECT site_id FROM item_site WHERE item_id = ? ORDER BY site_id", id.0).await?,
                media_order: self.media_order(id).await?,
                primary_media: self.primary_media(id).await?,
            },
            ImportResource::Media(_) => ImageMemberships::Media,
            ImportResource::ItemSet(id) => ImageMemberships::ItemSet {
                sites: self.set_positions(id).await?,
            },
        };
        Ok(Some(BeforeImage {
            values: self.image_values(target.id()).await?,
            template: row.resource_template_id,
            class: row.resource_class_id,
            owner: row.owner_id,
            is_public: row.is_public,
            modified: row.modified,
            memberships,
        }))
    }

    /// The resource's `modified`, read under the transaction's lock; `None` when
    /// the resource is gone.
    pub async fn modified_of(
        &mut self,
        target: ImportResource,
    ) -> Result<Option<Option<NaiveDateTime>>, DbError> {
        Ok(self
            .resource_row(target.id())
            .await?
            .map(|row| row.modified))
    }

    /// Put the resource back as `image` says. False when the resource is gone. An image of
    /// another kind is refused: the ledger stored it under this target, so it is corrupt.
    pub async fn restore(
        &mut self,
        target: ImportResource,
        image: &BeforeImage,
    ) -> Result<bool, DbError> {
        let fits = matches!(
            (target, &image.memberships),
            (ImportResource::Item(_), ImageMemberships::Item { .. })
                | (ImportResource::Media(_), ImageMemberships::Media)
                | (ImportResource::ItemSet(_), ImageMemberships::ItemSet { .. })
        );
        if !fits {
            return Err(DbError::Column {
                column: "image",
                reason: format!("before-image of another kind than {target:?}"),
            });
        }
        let Some(mut row) = self.resource_row(target.id()).await? else {
            return Ok(false);
        };
        if row.resource_type != kind_of(target) {
            return Ok(false);
        }
        self.restore_values(target.id(), &image.values).await?;
        row.resource_template_id = self.kept("resource_template", image.template).await?;
        row.resource_class_id = self.kept("resource_class", image.class).await?;
        row.owner_id = self.kept("user", image.owner).await?;
        row.is_public = image.is_public;
        update_resource_columns(self.conn, &row).await?;
        match (target, &image.memberships) {
            (
                ImportResource::Item(id),
                ImageMemberships::Item {
                    item_sets,
                    sites,
                    media_order,
                    primary_media,
                },
            ) => {
                let item_sets = self.kept_all("item_set", item_sets).await?;
                self.retain_item_sets(id, &item_sets).await?;
                for set in &item_sets {
                    sqlx::query(DB::insert_item_item_set())
                        .bind(bind_id(id))
                        .bind(bind_id(*set))
                        .execute(&mut *self.conn)
                        .await?;
                }
                let sites = self.kept_all("site", sites).await?;
                self.retain_item_sites(id, &sites).await?;
                self.add_item_sites(id, &sites).await?;
                self.restore_media_order(id, media_order).await?;
                let current = self.media_order(id).await?;
                let primary = primary_media.filter(|media| current.contains(media));
                self.set_primary_media(id, primary).await?;
            }
            (ImportResource::ItemSet(id), ImageMemberships::ItemSet { sites }) => {
                let mut kept = Vec::new();
                for (site, position) in sites {
                    if self.exists("site", site.0).await? {
                        kept.push((*site, *position));
                    }
                }
                let keep: Vec<_> = kept.iter().map(|(site, _)| *site).collect();
                self.retain_set_sites(id, &keep).await?;
                for (site, position) in kept {
                    self.put_set_in_site(id, site, position).await?;
                }
            }
            _ => {}
        }
        self.settle(target).await?;
        if let Some(modified) = image.modified {
            sqlx::query("UPDATE resource SET modified = ? WHERE id = ?")
                .bind(time::format(modified))
                .bind(bind_id(target.id()))
                .execute(&mut *self.conn)
                .await?;
        }
        Ok(true)
    }

    /// Recompute the title from the values and refresh the index rows the write changed.
    pub(super) async fn settle(&mut self, target: ImportResource) -> Result<(), DbError> {
        self.write_title(target.id()).await?;
        self.reindex(target).await
    }

    /// The title follows `ResourceTitleHydrator`: the first non-empty text of the template's title
    /// property, else of `dcterms:title`. A link has no text.
    pub(super) async fn write_title(&mut self, id: ResourceId) -> Result<(), DbError> {
        let property: Option<i64> = sqlx::query_scalar::<DB, Option<i64>>(&format!(
            "SELECT {} FROM resource WHERE id = ?",
            title_property("resource")
        ))
        .bind(bind_id(id))
        .fetch_optional(&mut *self.conn)
        .await?
        .flatten();
        let title: Option<String> = match property {
            Some(property) => sqlx::query_scalar::<DB, Option<String>>(TITLE_TEXT)
                .bind(bind_id(id))
                .bind(property)
                .fetch_optional(&mut *self.conn)
                .await?
                .flatten(),
            None => None,
        };
        sqlx::query("UPDATE resource SET title = ? WHERE id = ?")
            .bind(title)
            .bind(bind_id(id))
            .execute(&mut *self.conn)
            .await?;
        Ok(())
    }

    /// A resource's values as an image keeps them, each with its note.
    async fn image_values(&mut self, id: ResourceId) -> Result<Vec<ImageValue>, DbError> {
        let rows = self.values_of(id).await?;
        self.images_of(rows).await
    }

    /// Stored values as an image keeps them: two statements for each level of notes.
    pub(super) async fn images_of(
        &mut self,
        rows: Vec<ValueRow>,
    ) -> Result<Vec<ImageValue>, DbError> {
        let mut notes = Notes::default();
        let mut next = notes.of(&rows);
        while !next.is_empty() {
            for row in self.resource_rows(&next).await? {
                notes.rows.insert(row.id, row);
            }
            for id in &next {
                notes.values.insert(*id, Vec::new());
            }
            let values = self.values_where("resource_id", &next).await?;
            next = notes.of(&values);
            for value in values {
                notes
                    .values
                    .entry(value.resource_id)
                    .or_default()
                    .push(value);
            }
        }
        Ok(notes.images(rows))
    }

    async fn resource_rows(&mut self, ids: &[ResourceId]) -> Result<Vec<ResourceRow>, DbError> {
        const IDS_PER_STATEMENT: usize = 500;
        let mut found = Vec::new();
        for chunk in ids.chunks(IDS_PER_STATEMENT) {
            let mut statement = Statement::<DB>::new("SELECT * FROM resource WHERE id IN (");
            push_ids(&mut statement, chunk)?;
            statement.push(")");
            let (sql, arguments) = statement.into_parts();
            let rows = sqlx::query_with::<DB, _>(&sql, arguments)
                .fetch_all(&mut *self.conn)
                .await?;
            for row in &rows {
                found.push(ResourceRow::from_db_row::<DB>(row)?);
            }
        }
        Ok(found)
    }

    /// Give the resource the values of an image, in order. The values before the first
    /// difference stay; the rest are written again, each with the note that is there already or
    /// a new one.
    pub(super) async fn restore_values(
        &mut self,
        id: ResourceId,
        values: &[ImageValue],
    ) -> Result<(), DbError> {
        let rows = self.values_of(id).await?;
        let now = self.images_of(rows.clone()).await?;
        let kept = values
            .iter()
            .zip(&now)
            .take_while(|(value, now)| value.stands_in(now))
            .count();
        let (values, rows, now) = (&values[kept..], &rows[kept..], &now[kept..]);
        let notes = standing_notes(values, now);
        if let Some(first) = rows.first() {
            sqlx::query(DELETE_VALUES_FROM)
                .bind(bind_id(id))
                .bind(bind_id(first.id))
                .execute(&mut *self.conn)
                .await?;
        }
        for (at, row) in rows.iter().enumerate() {
            if let Some(note) = row.value_annotation_id
                && !notes.contains(&Some(at))
            {
                self.delete_annotation(note.as_resource()).await?;
            }
        }
        for (value, note) in values.iter().zip(notes) {
            let note = note.and_then(|at| rows[at].value_annotation_id);
            self.write_image_value(id, value, note).await?;
        }
        Ok(())
    }

    /// Write one value of an image, with the note `standing` or else its own made again. A value
    /// whose property or linked resource is gone is skipped.
    async fn write_image_value(
        &mut self,
        id: ResourceId,
        value: &ImageValue,
        standing: Option<AnnotationId>,
    ) -> Result<(), DbError> {
        let content = &value.content;
        let linked = match content.value_resource_id {
            Some(linked) => self.exists("resource", linked.0).await?,
            None => true,
        };
        if !linked || !self.exists("property", content.property_id.0).await? {
            if let Some(note) = standing {
                self.delete_annotation(note.as_resource()).await?;
            }
            return Ok(());
        }
        let mut new = content.on(id);
        new.value_annotation_id = match (standing, &value.note) {
            (Some(note), _) => Some(note),
            (None, Some(note)) => Some(self.write_image_note(note).await?),
            (None, None) => None,
        };
        insert_value(self.conn, &new).await?;
        Ok(())
    }

    /// Make a note of an image again. One whose details the image does not hold is private and
    /// has no owner.
    async fn write_image_note(&mut self, note: &ImageNote) -> Result<AnnotationId, DbError> {
        let resource = match &note.details {
            Some(details) => NewResource {
                owner_id: self.kept("user", details.owner).await?,
                resource_class_id: self.kept("resource_class", details.class).await?,
                resource_template_id: self.kept("resource_template", details.template).await?,
                thumbnail_id: self.kept("asset", details.thumbnail).await?,
                title: None,
                is_public: details.is_public,
                created: Some(details.created),
            },
            None => NewResource {
                is_public: false,
                ..NewResource::default()
            },
        };
        let made = insert_resource::<DB>(self.conn, &resource, resource_type::VALUE_ANNOTATION)
            .await?
            .id;
        sqlx::query("INSERT INTO value_annotation (id) VALUES (?)")
            .bind(bind_id(made))
            .execute(&mut *self.conn)
            .await?;
        for value in &note.values {
            Box::pin(self.write_image_value(made, value, None)).await?;
        }
        self.write_title(made).await?;
        Ok(AnnotationId(made.0))
    }

    /// The image's media keep their order, numbered from 1; a media the image does not list
    /// follows them in its current order.
    async fn restore_media_order(
        &mut self,
        item: ItemId,
        order: &[MediaId],
    ) -> Result<(), DbError> {
        let current = self.media_order(item).await?;
        let listed = order.iter().filter(|media| current.contains(media));
        let rest = current.iter().filter(|media| !order.contains(media));
        for (index, media) in listed.chain(rest).enumerate() {
            sqlx::query("UPDATE media SET position = ? WHERE id = ?")
                .bind(index as i64 + 1)
                .bind(bind_id(*media))
                .execute(&mut *self.conn)
                .await?;
        }
        Ok(())
    }

    pub(super) async fn media_order(&mut self, item: ItemId) -> Result<Vec<MediaId>, DbError> {
        self.ids(
            "SELECT id FROM media WHERE item_id = ? ORDER BY position, id",
            item.0,
        )
        .await
    }

    async fn primary_media(&mut self, item: ItemId) -> Result<Option<MediaId>, DbError> {
        let raw: Option<i64> =
            sqlx::query_scalar::<DB, Option<i64>>("SELECT primary_media_id FROM item WHERE id = ?")
                .bind(bind_id(item))
                .fetch_optional(&mut *self.conn)
                .await?
                .flatten();
        raw.map(|raw| Ok(MediaId(new_id(raw)?))).transpose()
    }

    async fn set_positions(
        &mut self,
        set: ItemSetId,
    ) -> Result<Vec<(crate::ids::SiteId, Option<i64>)>, DbError> {
        let rows: Vec<(i64, Option<i64>)> = sqlx::query_as::<DB, (i64, Option<i64>)>(
            "SELECT site_id, position FROM site_item_set WHERE item_set_id = ? ORDER BY site_id",
        )
        .bind(bind_id(set))
        .fetch_all(&mut *self.conn)
        .await?;
        rows.into_iter()
            .map(|(site, position)| Ok((crate::ids::SiteId(new_id(site)?), position)))
            .collect()
    }

    /// One id column of the rows a statement reads, binding one id.
    async fn ids<T: From<u64>>(&mut self, sql: &'static str, id: u64) -> Result<Vec<T>, DbError> {
        let raw: Vec<i64> = sqlx::query_scalar::<DB, i64>(sql)
            .bind(bind_id(id))
            .fetch_all(&mut *self.conn)
            .await?;
        raw.into_iter()
            .map(|raw| Ok(T::from(new_id(raw)?)))
            .collect()
    }

    async fn exists(&mut self, table: &'static str, id: u64) -> Result<bool, DbError> {
        let sql = format!("SELECT 1 FROM {table} WHERE id = ?");
        let found = sqlx::query(&sql)
            .bind(bind_id(id))
            .fetch_optional(&mut *self.conn)
            .await?;
        Ok(found.is_some())
    }

    /// The id when its row still exists, else none, as `ON DELETE SET NULL` would leave it.
    async fn kept<T: Copy + Into<u64>>(
        &mut self,
        table: &'static str,
        id: Option<T>,
    ) -> Result<Option<T>, DbError> {
        match id {
            Some(id) if self.exists(table, id.into()).await? => Ok(Some(id)),
            _ => Ok(None),
        }
    }

    async fn kept_all<T: Copy + Into<u64>>(
        &mut self,
        table: &'static str,
        ids: &[T],
    ) -> Result<Vec<T>, DbError> {
        let mut kept = Vec::new();
        for id in ids {
            if self.exists(table, (*id).into()).await? {
                kept.push(*id);
            }
        }
        Ok(kept)
    }
}

/// The notes [`ImportWrites::images_of`] has read, and their values.
#[derive(Default)]
struct Notes {
    rows: HashMap<ResourceId, ResourceRow>,
    values: HashMap<ResourceId, Vec<ValueRow>>,
}

impl Notes {
    /// The notes of `rows` not read yet.
    fn of(&self, rows: &[ValueRow]) -> Vec<ResourceId> {
        rows.iter()
            .filter_map(|row| row.value_annotation_id)
            .map(|id| id.as_resource())
            .filter(|id| !self.values.contains_key(id))
            .collect()
    }

    /// `rows` with their notes. Each note is taken once, so a loop of notes ends.
    fn images(&mut self, rows: Vec<ValueRow>) -> Vec<ImageValue> {
        rows.into_iter()
            .map(|row| ImageValue {
                note: row
                    .value_annotation_id
                    .and_then(|id| self.rows.remove(&id.as_resource()))
                    .map(|note| self.image(note)),
                content: ValueContent {
                    property_id: row.property_id,
                    value_resource_id: row.value_resource_id,
                    value_annotation_id: None,
                    r#type: row.r#type,
                    lang: row.lang,
                    value: row.value,
                    uri: row.uri,
                    is_public: row.is_public,
                },
            })
            .collect()
    }

    fn image(&mut self, note: ResourceRow) -> ImageNote {
        let values = self.values.remove(&note.id).unwrap_or_default();
        ImageNote {
            details: Some(NoteDetails {
                owner: note.owner_id,
                class: note.resource_class_id,
                template: note.resource_template_id,
                thumbnail: note.thumbnail_id,
                is_public: note.is_public,
                created: note.created,
            }),
            values: self.images(values),
        }
    }
}

/// For each value, the place in `now` of the note it goes on with: one that is the note already,
/// of the same value if it is there, else of another value of the property. Each is taken once.
fn standing_notes(values: &[ImageValue], now: &[ImageValue]) -> Vec<Option<usize>> {
    let mut notes: Vec<Option<usize>> = vec![None; values.len()];
    let mut taken: Vec<bool> = now.iter().map(|now| now.note.is_none()).collect();
    for same_content in [true, false] {
        for (value, note) in values.iter().zip(&mut notes) {
            if note.is_some() || value.note_values().is_empty() && !same_content {
                continue;
            }
            *note = (0..now.len()).find(|at| {
                let stored = &now[*at];
                !taken[*at]
                    && stored.content.property_id == value.content.property_id
                    && (!same_content || stored.content == value.content)
                    && value.note_stands_in(stored)
            });
            if let Some(at) = *note {
                taken[at] = true;
            }
        }
    }
    notes
}

fn kind_of(target: ImportResource) -> &'static str {
    match target {
        ImportResource::Item(_) => resource_type::ITEM,
        ImportResource::Media(_) => resource_type::MEDIA,
        ImportResource::ItemSet(_) => resource_type::ITEM_SET,
    }
}
