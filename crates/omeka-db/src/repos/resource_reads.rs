//! List reads over resources that the API serves straight from SQL: one window of items with the
//! total its filter matches, and every resource of one kind.
//!
//! Upstream `AbstractAdapter::search` counts the filter and then selects the page. The window
//! does both in one statement: a scalar `(SELECT COUNT(*) ...)` over the same `FROM` and `WHERE`
//! carries the total beside each row. A window function would carry it too, but
//! `COUNT(*) OVER ()` makes the engine build every matching row before `LIMIT` applies, where the
//! scalar count lets the page stop at its last row.

use sqlx::{ColumnIndex, Decode, Encode, Executor, IntoArguments, Type};

use super::query::{push_ids, push_row_visibility};
use super::resources::{ITEM_FROM, ITEM_PROJECTION, push_item_filter};
use super::{
    ItemFilter, ItemRepo, MediaVisibility, Paging, QueryFilter, ResourceRepo, Statement,
    fetch_rows, push_paging,
};
use crate::DbError;
use crate::backend::Backend;
use crate::rows::{ItemRow, ResourceRow};

/// The filter of one item window.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ItemWindow {
    /// `id`, the base filter `AbstractEntityAdapter::buildBaseQuery` renders first. `None` adds
    /// nothing; an empty list matches no item.
    pub ids: Option<Vec<i64>>,
    pub filter: ItemFilter,
    /// The advanced search half, `item_set_id[]` and `site_id` among it.
    pub query: QueryFilter,
    /// Who reads: every row for `view-all`, else public rows and the caller's own, the rule
    /// `Actor::sees_resource` applies.
    pub visibility: MediaVisibility,
    pub order: ListOrder,
    /// The highest first, where the default is the lowest.
    pub descending: bool,
}

/// The resource column a window is ordered by. Rows with the same time follow the id, in the
/// order's own direction, and a row with no `modified` stands before every row with one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ListOrder {
    #[default]
    Id,
    Created,
    Modified,
}

impl ListOrder {
    /// The column read before the id, which orders alone when there is none.
    fn column(self) -> Option<&'static str> {
        match self {
            Self::Id => None,
            Self::Created => Some("resource.created"),
            Self::Modified => Some("resource.modified"),
        }
    }
}

/// One window of items and the number of items the filter matches.
#[derive(Debug, Clone, PartialEq)]
pub struct ItemPage {
    pub total: i64,
    pub rows: Vec<ItemRow>,
}

impl<DB: Backend> ItemRepo<'_, DB>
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
    /// The items of one window in the window's order, and the total the filter matches.
    ///
    /// `limit` and `offset` are zero or more: SQLite reads a negative `LIMIT` as no limit, and
    /// MySQL refuses it.
    ///
    /// A window past the last row, or of no rows, returns no row to carry the total, so only those
    /// run a second statement to count. Any other empty first window means the filter matched
    /// nothing.
    pub async fn window(
        &self,
        window: &ItemWindow,
        limit: i64,
        offset: i64,
    ) -> Result<ItemPage, DbError> {
        let mut statement = Statement::<DB>::new(ITEM_PROJECTION);
        statement.push(", (SELECT COUNT(*)");
        push_matching(&mut statement, window)?;
        statement.push(") AS total");
        push_matching(&mut statement, window)?;
        let direction = if window.descending { "DESC" } else { "ASC" };
        statement.push(" ORDER BY ");
        if let Some(column) = window.order.column() {
            statement.push(&format!("{column} {direction}, "));
        }
        statement.push(&format!("resource.id {direction}"));
        push_paging(&mut statement, &Paging::new(limit, offset))?;
        let (sql, arguments) = statement.into_parts();
        let rows: Vec<DB::Row> = fetch_rows(&sql, arguments, self.pool).await?;
        let total = match rows.first() {
            Some(row) => DB::int(row, "total")?,
            None if offset == 0 && limit > 0 => 0,
            None => {
                let mut statement = Statement::<DB>::new("SELECT COUNT(*) AS total");
                push_matching(&mut statement, window)?;
                let (sql, arguments) = statement.into_parts();
                let rows: Vec<DB::Row> = fetch_rows(&sql, arguments, self.pool).await?;
                rows.first().map_or(Ok(0), |row| DB::int(row, "total"))?
            }
        };
        let rows = rows
            .iter()
            .map(ItemRow::from_db_row::<DB>)
            .collect::<Result<_, _>>()?;
        Ok(ItemPage { total, rows })
    }
}

impl<DB: Backend> ResourceRepo<'_, DB>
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
    /// Every resource of one kind (`rows::resource_type`), in id order.
    pub async fn list_of_type(&self, resource_type: &str) -> Result<Vec<ResourceRow>, DbError> {
        let rows = sqlx::query::<DB>("SELECT * FROM resource WHERE resource_type = ? ORDER BY id")
            .bind(resource_type)
            .fetch_all(self.pool)
            .await?;
        rows.iter().map(ResourceRow::from_db_row::<DB>).collect()
    }
}

/// The `FROM` and `WHERE` of the items a window's caller may see.
fn push_matching<'q, DB: Backend>(
    statement: &mut Statement<'q, DB>,
    window: &ItemWindow,
) -> Result<(), DbError>
where
    for<'x> i64: Encode<'x, DB> + Type<DB>,
    for<'x> bool: Encode<'x, DB> + Type<DB>,
    for<'x> String: Encode<'x, DB> + Type<DB>,
{
    statement.push(ITEM_FROM);
    push_item_filter(statement, &window.filter, &window.query)?;
    if let Some(ids) = &window.ids {
        push_ids(statement, ids)?;
    }
    push_row_visibility(statement, window.visibility, "resource")
}

/// `Actor::sees_resource` as SQL on one resource alias: every row for `view-all`, else public rows
/// and the caller's own. A count that must equal a list total keeps its rows through this.
pub(super) fn push_visibility(
    sql: &mut String,
    binds: &mut Vec<i64>,
    visibility: MediaVisibility,
    alias: &str,
) {
    match visibility {
        MediaVisibility::All => {}
        MediaVisibility::Actor(Some(user)) => {
            sql.push_str(&format!(
                " AND ({alias}.is_public = 1 OR {alias}.owner_id = ?)"
            ));
            binds.push(user.0 as i64);
        }
        MediaVisibility::Actor(None) => sql.push_str(&format!(" AND {alias}.is_public = 1")),
    }
}

/// An empty list renders `NULL`, which no id equals, so `IN (NULL)` matches no row on both engines
/// where `IN ()` is a MySQL syntax error.
pub(super) fn push_list(sql: &mut String, binds: &mut Vec<i64>, values: impl Iterator<Item = i64>) {
    let before = binds.len();
    for (index, value) in values.enumerate() {
        if index > 0 {
            sql.push_str(", ");
        }
        sql.push('?');
        binds.push(value);
    }
    if binds.len() == before {
        sql.push_str("NULL");
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use crate::ids::{ItemSetId, UserId};
    use sqlx::Sqlite;

    fn matching(window: &ItemWindow) -> String {
        let mut statement = Statement::<Sqlite>::new("");
        push_matching(&mut statement, window).unwrap();
        statement.into_parts().0
    }

    #[test]
    fn the_filter_stands_before_the_id_list_and_the_visibility() {
        let window = ItemWindow {
            ids: Some(vec![149, 150]),
            filter: ItemFilter {
                owner_id: Some(UserId(3)),
                is_public: Some(true),
                ..ItemFilter::default()
            },
            query: QueryFilter {
                item_set_ids: vec![ItemSetId(6), ItemSetId(7)],
                ..QueryFilter::default()
            },
            visibility: MediaVisibility::Actor(Some(UserId(9))),
            ..ItemWindow::default()
        };
        assert_eq!(
            matching(&window),
            " FROM item JOIN resource ON resource.id = item.id \
             WHERE 1 = 1 AND resource.owner_id = ? AND resource.is_public = ? \
             AND EXISTS (SELECT 1 FROM item_item_set WHERE item_item_set.item_id = resource.id \
             AND item_item_set.item_set_id IN (?, ?)) \
             AND resource.id IN (NULL, ?, ?) \
             AND (resource.is_public = 1 OR resource.owner_id = ?)"
        );
    }

    #[test]
    fn an_anonymous_caller_sees_public_rows_and_a_privileged_one_every_row() {
        let anyone = ItemWindow {
            visibility: MediaVisibility::Actor(None),
            ..ItemWindow::default()
        };
        assert!(matching(&anyone).ends_with(" WHERE 1 = 1 AND (resource.is_public = 1)"));
        assert!(matching(&ItemWindow::default()).ends_with(" WHERE 1 = 1"));
    }
}
