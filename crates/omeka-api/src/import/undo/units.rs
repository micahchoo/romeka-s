//! The ledger rows as the undo deals with them: an item the import made with its files, and
//! everything else row by row.

use std::collections::HashMap;

use omeka_db::Backend;
use omeka_db::ids::{ImportId, ItemId};
use omeka_db::repos::ImportTouchRepo;
use omeka_db::rows::{ImportChange, ImportResourceRow, ImportTarget};
use sqlx::{ColumnIndex, Decode, Encode, Executor, IntoArguments, Pool, Type};

use super::UndoError;

/// What the undo deals with at one time.
pub(super) enum Unit {
    One(ImportResourceRow),
    /// An item the import made, with the media it made in it.
    Item {
        row: ImportResourceRow,
        files: Vec<ImportResourceRow>,
    },
}

impl Unit {
    pub fn rows(&self) -> usize {
        match self {
            Self::One(_) => 1,
            Self::Item { files, .. } => 1 + files.len(),
        }
    }
}

/// The rows in the order of [`order`], but each media that is in an item of the import with that
/// item.
pub(super) async fn units<DB>(
    pool: &Pool<DB>,
    import: ImportId,
    rows: Vec<ImportResourceRow>,
) -> Result<Vec<Unit>, UndoError>
where
    DB: Backend,
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    for<'q> DB::Arguments<'q>: IntoArguments<'q, DB>,
    usize: ColumnIndex<DB::Row>,
    for<'x> i64: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> String: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> &'x str: Encode<'x, DB> + Type<DB> + ColumnIndex<DB::Row>,
{
    let holders = ImportTouchRepo::<DB>::new(pool)
        .items_of_media(import)
        .await?;
    let mut files: HashMap<ItemId, Vec<ImportResourceRow>> = rows
        .iter()
        .filter(|row| row.change == ImportChange::Created)
        .filter_map(|row| match row.target {
            ImportTarget::Item(item) => Some((item, Vec::new())),
            _ => None,
        })
        .collect();
    let mut units = Vec::new();
    // Media come before items.
    for row in rows {
        let made = row.change == ImportChange::Created;
        match row.target {
            ImportTarget::Media(media) if made => {
                let holder = holders.get(&media).and_then(|item| files.get_mut(item));
                match holder {
                    Some(files) => files.push(row),
                    None => units.push(Unit::One(row)),
                }
            }
            ImportTarget::Item(item) if made => {
                let files = files.remove(&item).unwrap_or_default();
                units.push(Unit::Item { row, files });
            }
            _ => units.push(Unit::One(row)),
        }
    }
    Ok(units)
}
