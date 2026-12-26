//! Which of the resources that values name as their notes may go with those values.
//!
//! `value.value_annotation_id` should name an annotation that belongs to that one value. A damaged
//! database can name an item, a media or an item set there, or one note twice, and a delete that
//! trusts the column takes a whole record along.

use std::collections::HashSet;

use sqlx::{ColumnIndex, Decode, Encode, Executor, IntoArguments, Type};

use super::Statement;
use super::relations::push_ids;
use crate::DbError;
use crate::backend::Backend;
use crate::ids::ResourceId;
use crate::rows::resource_type;

/// Those of `named` that are annotations and that no value names but those of `owners` and its own.
pub(super) async fn own_notes<DB: Backend>(
    conn: &mut DB::Connection,
    owners: &HashSet<ResourceId>,
    named: &[ResourceId],
) -> Result<Vec<ResourceId>, DbError>
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    for<'q> DB::Arguments<'q>: IntoArguments<'q, DB>,
    for<'x> i64: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> Option<i64>: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> &'x str: Encode<'x, DB> + Type<DB> + ColumnIndex<DB::Row>,
{
    const IDS_PER_STATEMENT: usize = 500;
    let mut notes: HashSet<ResourceId> = HashSet::new();
    let mut shared: HashSet<ResourceId> = HashSet::new();
    for chunk in named.chunks(IDS_PER_STATEMENT) {
        let mut statement = Statement::<DB>::new(
            "SELECT resource.id, value.resource_id AS named_by FROM resource
             LEFT JOIN value ON value.value_annotation_id = resource.id
             WHERE resource.resource_type = ",
        );
        statement.bind(resource_type::VALUE_ANNOTATION)?;
        statement.push(" AND resource.id IN (");
        push_ids(&mut statement, chunk)?;
        statement.push(")");
        let (sql, arguments) = statement.into_parts();
        let rows = sqlx::query_with::<DB, _>(&sql, arguments)
            .fetch_all(&mut *conn)
            .await?;
        for row in &rows {
            let note: ResourceId = DB::id(row, "id")?;
            notes.insert(note);
            let named_by: Option<ResourceId> = DB::opt_id(row, "named_by")?;
            if named_by.is_some_and(|by| by != note && !owners.contains(&by)) {
                shared.insert(note);
            }
        }
    }
    // In the order of `named`, each once.
    let mut own = Vec::with_capacity(notes.len());
    for id in named {
        if !shared.contains(id) && notes.remove(id) {
            own.push(*id);
        }
    }
    Ok(own)
}
