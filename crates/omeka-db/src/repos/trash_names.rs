//! The stored files the trash of bulk deletes holds by name.
//!
//! A trashed record has no `media` row, but its snapshot still names its files: under `trash/`, or
//! at their own paths when the delete stopped before it moved them. Code that asks "does anything
//! name this file?" asks here as well as in `media`.

use std::collections::BTreeSet;

use chrono::NaiveDateTime;
use sqlx::{ColumnIndex, Decode, Encode, Executor, IntoArguments, Type};

use super::{BulkRepo, Statement, bind_id};
use crate::DbError;
use crate::backend::Backend;
use crate::ids::{BulkId, ItemId, MediaId};
use crate::rows::TrashImage;
use crate::time;

/// Snapshots read at once: one can hold every row of an item with hundreds of files.
const PAGE: i64 = 100;

/// A storage id and its original's extension, as a `media` row or a snapshot of one names them.
type StoredName = (String, Option<String>);

impl<DB: Backend> BulkRepo<'_, DB>
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    for<'q> DB::Arguments<'q>: IntoArguments<'q, DB>,
    usize: ColumnIndex<DB::Row>,
    for<'x> i64: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> Option<i64>: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> String: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> Option<String>: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> &'x str: Encode<'x, DB> + Type<DB> + ColumnIndex<DB::Row>,
{
    /// The files every snapshot in the trash names. A run whose purge began but did not end
    /// counts too: its files are the purge's to delete.
    pub async fn trashed_names(&self) -> Result<Vec<StoredName>, DbError> {
        let mut names = Vec::new();
        self.each_trashed(|image| push_names_of(image, &mut names))
            .await?;
        Ok(names)
    }

    /// The ids of the media every snapshot in the trash holds, as [`Self::trashed_names`] counts
    /// the trash.
    pub async fn trashed_media(&self) -> Result<BTreeSet<MediaId>, DbError> {
        let mut media = BTreeSet::new();
        self.each_trashed(|image| media.extend(image.media_ids().into_iter().map(MediaId)))
            .await?;
        Ok(media)
    }

    async fn each_trashed(&self, mut visit: impl FnMut(&TrashImage)) -> Result<(), DbError> {
        let mut after = (BulkId(0), ItemId(0));
        loop {
            let rows = sqlx::query(
                "SELECT t.bulk_id, t.item_id, t.image FROM romeka_bulk_target t
                 JOIN romeka_bulk b ON b.id = t.bulk_id
                 WHERE b.kind = 'delete' AND t.image IS NOT NULL AND t.state IN ('done', 'kept')
                   AND (t.bulk_id > ? OR (t.bulk_id = ? AND t.item_id > ?))
                 ORDER BY t.bulk_id, t.item_id LIMIT ?",
            )
            .bind(bind_id(after.0))
            .bind(bind_id(after.0))
            .bind(bind_id(after.1))
            .bind(PAGE)
            .fetch_all(self.pool)
            .await?;
            let Some(last) = rows.last() else {
                return Ok(());
            };
            after = (DB::id(last, "bulk_id")?, DB::id(last, "item_id")?);
            for row in &rows {
                visit(&TrashImage::from_json(&DB::json(row, "image")?)?);
            }
        }
    }

    /// The names a `media` row or a snapshot gives to any of `storage_ids` now. One statement, so
    /// a record that moves between its rows and the trash is seen in one of the two. Snapshots of
    /// runs that ended before `since` are left out: a caller that read [`Self::trashed_names`]
    /// after that time knows them, and reading each one again for each file would be slow. A
    /// name may differ from the one asked for in case only, as the columns compare.
    pub async fn names_now(
        &self,
        storage_ids: &[String],
        since: NaiveDateTime,
    ) -> Result<Vec<StoredName>, DbError> {
        if storage_ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut statement = Statement::<DB>::new(
            "SELECT storage_id, extension, NULL AS image FROM media WHERE storage_id IN (",
        );
        for (index, id) in storage_ids.iter().enumerate() {
            if index > 0 {
                statement.push(", ");
            }
            statement.bind(id.clone())?;
        }
        // A run that is at work has no `ended`. The runs are a subquery, not a join: SQLite reads
        // the snapshots of every run first in a join.
        statement.push(
            ") UNION ALL
             SELECT NULL, NULL, t.image FROM romeka_bulk_target t
             WHERE t.bulk_id IN (SELECT id FROM romeka_bulk WHERE kind = 'delete'
                                 AND (ended IS NULL OR ended >= ",
        );
        statement.bind(time::format(since))?;
        statement.push(")) AND t.image IS NOT NULL AND t.state IN ('done', 'kept') AND (");
        for (index, id) in storage_ids.iter().enumerate() {
            if index > 0 {
                statement.push(" OR ");
            }
            statement.push("INSTR(t.image, ");
            // As the snapshot's JSON spells it, quotes included.
            statement.bind(serde_json::Value::from(id.as_str()).to_string())?;
            statement.push(") > 0");
        }
        statement.push(")");
        let (sql, arguments) = statement.into_parts();
        let rows = sqlx::query_with::<DB, _>(&sql, arguments)
            .fetch_all(self.pool)
            .await?;
        let mut names = Vec::new();
        for row in &rows {
            if let Some(storage_id) = DB::opt_text(row, "storage_id")? {
                names.push((storage_id, DB::opt_text(row, "extension")?));
            } else if let Some(image) = DB::opt_json(row, "image")? {
                push_names_of(&TrashImage::from_json(&image)?, &mut names);
            }
        }
        Ok(names)
    }
}

fn push_names_of(image: &TrashImage, names: &mut Vec<StoredName>) {
    let files = image.media_files().into_iter();
    names.extend(files.map(|media| (media.storage_id, media.extension)));
}
