//! The `fulltext_search` row of an item, an item set or a media. Every writer of the index builds
//! it here, so a record has one row whoever wrote it last.
//!
//! Every save of a record writes it on the record's transaction, so the row commits with the record.
//! The row of the item of a file that an api write changed, and the rows of the job
//! `IndexFulltextSearch`, have a transaction of their own
//! ([`FulltextRepo::index`](super::FulltextRepo::index)).
//!
//! `AbstractResourceEntityAdapter::getFulltextText` joins the text of every public value and the
//! public values of its annotation, `ItemAdapter::getFulltextText` appends each media's text, and
//! `MediaAdapter::getFulltextText` appends the html renderer's text. A media write re-saves its
//! item, whose text includes it.
//!
//! One row answers every caller, so it holds only what everyone who may open the record may read:
//! a visitor for a public record, its owner for a private one. The title of a linked record and
//! the text of an item's media are in it only when those readers may open them. A title or a value
//! that is private is in no row. Upstream asks this of the values alone.

use std::collections::{BTreeSet, HashMap};

use serde_json::Value;
use sqlx::{ColumnIndex, Decode, Encode, Executor, IntoArguments, Type};

use super::import_writes::ImportWrites;
use super::query::push_row_visibility;
use super::relations::{hidden_titles_statement, open_titles_statement, push_ids};
use super::{MediaVisibility, Statement, bind_id, bind_opt_id};
use crate::DbError;
use crate::backend::Backend;
use crate::fulltext::{linked_resource, strip_tags, value_text};
use crate::ids::{ItemId, ResourceId};
use crate::rows::{ImportResource, ResourceRow, ValueRow};

/// The caller who may read the least of those who may open the record: `view-all` reads all.
fn readers(row: &ResourceRow) -> MediaVisibility {
    match (row.is_public, row.owner_id) {
        (true, _) => MediaVisibility::Actor(None),
        (false, Some(owner)) => MediaVisibility::Actor(Some(owner)),
        (false, None) => MediaVisibility::All,
    }
}

/// A media as the index reads it.
struct IndexedMedia {
    id: ResourceId,
    item: ItemId,
    /// `Renderer\Html::getFulltextText`. No other renderer has text.
    text: String,
}

/// The values of each resource already read, an empty list where it has none.
pub(super) type ReadValues = HashMap<ResourceId, Vec<ValueRow>>;

impl<'t, DB: Backend> ImportWrites<'t, DB>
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
    /// Write the index row of `target`, and of its item when `target` is a media.
    pub(super) async fn reindex(&mut self, target: ImportResource) -> Result<(), DbError> {
        if let Some(item) = self.index_row(target).await? {
            self.index_row(ImportResource::Item(item)).await?;
        }
        Ok(())
    }

    /// Write the item's index row after the last of its media. The row holds the text of every
    /// media, so a row for each media would read them all each time, under the write lock.
    pub async fn index_item(&mut self, item: ItemId) -> Result<(), DbError> {
        self.index_row(ImportResource::Item(item)).await?;
        Ok(())
    }

    /// The values the rows of `targets` are built from: their own and, for an item, its media's.
    pub(super) async fn values_for_rows(
        &mut self,
        targets: &[ImportResource],
    ) -> Result<ReadValues, DbError> {
        let own: Vec<ResourceId> = targets.iter().map(|target| target.id()).collect();
        let mut statement = Statement::<DB>::new("SELECT id FROM media WHERE item_id IN (");
        push_ids(&mut statement, &own)?;
        statement.push(")");
        let (sql, arguments) = statement.into_parts();
        let media = sqlx::query_with::<DB, _>(sql, arguments)
            .fetch_all(&mut *self.conn)
            .await?;
        // A media can be one of `targets` beside its item; its values are read once.
        let mut ids: BTreeSet<ResourceId> = own.into_iter().collect();
        for row in &media {
            ids.insert(DB::id(row, "id")?);
        }
        let mut read = ReadValues::new();
        self.read_values(ids, &mut read).await?;
        Ok(read)
    }

    /// Add to `read` the values of those of `ids` it does not hold, read together.
    async fn read_values(
        &mut self,
        ids: impl IntoIterator<Item = ResourceId>,
        read: &mut ReadValues,
    ) -> Result<(), DbError> {
        let ids: Vec<ResourceId> = ids
            .into_iter()
            .filter(|id| !read.contains_key(id))
            .collect();
        read.extend(ids.iter().map(|id| (*id, Vec::new())));
        for value in self.values_where("resource_id", &ids).await? {
            read.entry(value.resource_id).or_default().push(value);
        }
        Ok(())
    }

    /// Write the index row of `target` alone. Answers the item of a media, whose row is now old.
    pub(super) async fn index_row(
        &mut self,
        target: ImportResource,
    ) -> Result<Option<ItemId>, DbError> {
        self.index_row_from(target, &mut ReadValues::new()).await
    }

    /// The values of `id`: those `read` holds, else those stored.
    async fn take_values(
        &mut self,
        id: ResourceId,
        read: &mut ReadValues,
    ) -> Result<Vec<ValueRow>, DbError> {
        match read.remove(&id) {
            Some(values) => Ok(values),
            None => self.values_of(id).await,
        }
    }

    /// [`Self::index_row`] from the values in `read`.
    pub(super) async fn index_row_from(
        &mut self,
        target: ImportResource,
        read: &mut ReadValues,
    ) -> Result<Option<ItemId>, DbError> {
        let id = target.id();
        let Some(row) = self.resource_row(id).await? else {
            return Ok(None);
        };
        let owner_id = row.owner_id;
        let is_public = row.is_public;
        let readers = readers(&row);
        let values = self.take_values(id, read).await?;
        let title = self.public_title(row, &values).await?;
        let mut texts = self.value_texts(values, readers).await?;
        let mut item = None;
        match target {
            ImportResource::Item(_) => {
                let files = self.media_rows("media.item_id", id, readers).await?;
                self.read_values(files.iter().map(|media| media.id), read)
                    .await?;
                for media in files {
                    let values = self.take_values(media.id, read).await?;
                    texts.extend(
                        self.value_texts(values, readers)
                            .await?
                            .into_iter()
                            .chain([media.text])
                            .filter(|text| !text.is_empty()),
                    );
                }
            }
            ImportResource::Media(_) => {
                for media in self
                    .media_rows("media.id", id, MediaVisibility::All)
                    .await?
                {
                    item = Some(media.item);
                    if !media.text.is_empty() {
                        texts.push(media.text);
                    }
                }
            }
            ImportResource::ItemSet(_) => {}
        }
        sqlx::query(DB::upsert_fulltext_search())
            .bind(bind_id(id))
            .bind(target.index_name())
            .bind(bind_opt_id(owner_id))
            .bind(is_public)
            .bind(title)
            .bind(texts.join("\n"))
            .execute(&mut *self.conn)
            .await?;
        Ok(item)
    }

    /// The title a visitor is shown: the stored one, unless it came from a private value. A
    /// record with no private value needs no query to know.
    async fn public_title(
        &mut self,
        row: ResourceRow,
        values: &[ValueRow],
    ) -> Result<Option<String>, DbError> {
        if values.iter().all(|value| value.is_public) {
            return Ok(row.title);
        }
        let (sql, arguments) =
            hidden_titles_statement::<DB>(&[row.id], MediaVisibility::Actor(None))?.into_parts();
        let hidden = sqlx::query_with::<DB, _>(sql, arguments)
            .fetch_optional(&mut *self.conn)
            .await?;
        match hidden {
            Some(shown) => DB::opt_text(&shown, "shown"),
            None => Ok(row.title),
        }
    }

    /// The text of each public value, then the public values of its annotation.
    async fn value_texts(
        &mut self,
        values: Vec<ValueRow>,
        readers: MediaVisibility,
    ) -> Result<Vec<String>, DbError> {
        let mut public = Vec::new();
        for value in values.into_iter().filter(|value| value.is_public) {
            let annotation = value.value_annotation_id;
            public.push(value);
            if let Some(annotation) = annotation {
                let inner = self.values_of(annotation.as_resource()).await?;
                public.extend(inner.into_iter().filter(|value| value.is_public));
            }
        }
        let titles = self
            .open_titles(public.iter().filter_map(linked_resource).collect(), readers)
            .await?;
        Ok(public
            .iter()
            .map(|value| {
                let title = linked_resource(value).and_then(|id| titles.get(&id).cloned());
                value_text(value, title)
            })
            .collect())
    }

    /// The public titles of the linked records that `readers` may open.
    async fn open_titles(
        &mut self,
        ids: BTreeSet<ResourceId>,
        readers: MediaVisibility,
    ) -> Result<HashMap<ResourceId, String>, DbError> {
        const IDS_PER_STATEMENT: usize = 1000;
        let ids: Vec<ResourceId> = ids.into_iter().collect();
        let mut titles = HashMap::new();
        for chunk in ids.chunks(IDS_PER_STATEMENT) {
            let (sql, arguments) = open_titles_statement::<DB>(chunk, readers)?.into_parts();
            let rows = sqlx::query_with::<DB, _>(sql, arguments)
                .fetch_all(&mut *self.conn)
                .await?;
            for row in &rows {
                if let Some(title) = DB::opt_text(row, "shown")? {
                    titles.insert(DB::id(row, "id")?, title);
                }
            }
        }
        Ok(titles)
    }

    /// The media whose `column` is `id` and that `readers` may see, in the item's order.
    async fn media_rows(
        &mut self,
        column: &'static str,
        id: ResourceId,
        readers: MediaVisibility,
    ) -> Result<Vec<IndexedMedia>, DbError> {
        // `CROSS JOIN` keeps SQLite from reading every public resource first.
        let mut statement = Statement::<DB>::new(&format!(
            "SELECT media.id, media.item_id, media.renderer, media.data \
             FROM media CROSS JOIN resource ON resource.id = media.id WHERE {column} = "
        ));
        statement.bind(bind_id(id))?;
        push_row_visibility(&mut statement, readers, "resource")?;
        statement.push(" ORDER BY media.position, media.id");
        let (sql, arguments) = statement.into_parts();
        let rows = sqlx::query_with::<DB, _>(sql, arguments)
            .fetch_all(&mut *self.conn)
            .await?;
        rows.iter()
            .map(|row| {
                let data = match DB::text(row, "renderer")?.as_str() {
                    "html" => DB::opt_json(row, "data")?,
                    _ => None,
                };
                let html = data
                    .as_ref()
                    .and_then(|data| data.get("html"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                Ok(IndexedMedia {
                    id: DB::id(row, "id")?,
                    item: DB::id(row, "item_id")?,
                    text: strip_tags(html),
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_tags_drops_markup_and_decodes_entities() {
        assert_eq!(strip_tags("<p>Bronze &amp; iron</p>"), "Bronze & iron");
        assert_eq!(strip_tags("a < b"), "a ");
        assert_eq!(strip_tags("caf&#233;"), "café");
        assert_eq!(strip_tags("&#x27;quoted&#x27; &bogus;"), "'quoted' &bogus;");
    }
}
