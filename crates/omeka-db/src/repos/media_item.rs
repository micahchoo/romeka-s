//! The item half of who sees a media, as one SQL condition on a resource alias.
//!
//! Upstream's `Module::filterMedia` joins the item to every read of a media: a caller without
//! `view-all` finds a media only when its item is public or theirs. `ResourceVisibilityFilter`
//! asks the same of the media itself, so a media needs both. Making an item private does not
//! change its media, so the media's own row does not answer this.
//!
//! The alias may carry any resource. A row that is not a media has no item and passes, so a
//! statement over mixed kinds renders the condition once. Every statement that reads media, or
//! resources that can be media, for a caller renders it beside its own test of the row, unless
//! the caller is already known to see the item.

use sqlx::{Encode, Type};

use super::{MediaVisibility, Statement};
use crate::DbError;
use crate::backend::Backend;

/// How many rows the condition is asked about, which decides how it reads the items. Both forms
/// give one answer; `tests/media_item.rs` holds them to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Rows {
    /// Rows a statement names by id, or finds a few of: the item of each is looked up.
    Named,
    /// A whole list: the media of the items hidden from the caller are read once. An archive with
    /// no private item has none, so its lists pay nothing per row.
    List,
}

/// The condition, led by ` AND `, and the user id its one placeholder binds. `None` for
/// `view-all`, which sees every media.
///
/// The unary plus in the `Named` form keeps SQLite on the item's id and off the index on
/// `is_public`. It changes no result, and MySQL drops it when it parses.
fn clause(visibility: MediaVisibility, alias: &str, rows: Rows) -> Option<(String, Option<i64>)> {
    let MediaVisibility::Actor(user) = visibility else {
        return None;
    };
    let not_theirs = match user {
        Some(_) => " AND (media_item.owner_id IS NULL OR media_item.owner_id <> ?)",
        None => "",
    };
    let text = match rows {
        Rows::Named => format!(
            " AND NOT EXISTS (SELECT 1 FROM media item_media \
             JOIN resource media_item ON media_item.id = item_media.item_id \
             WHERE item_media.id = {alias}.id AND +media_item.is_public = 0{not_theirs})"
        ),
        Rows::List => format!(
            " AND {alias}.id NOT IN (SELECT item_media.id FROM resource media_item \
             JOIN media item_media ON item_media.item_id = media_item.id \
             WHERE media_item.is_public = 0{not_theirs})"
        ),
    };
    Some((text, user.map(|user| user.0 as i64)))
}

/// Append the condition to SQL whose binds are collected beside it, in clause order.
pub(crate) fn push_item_seen(
    sql: &mut String,
    binds: &mut Vec<i64>,
    visibility: MediaVisibility,
    alias: &str,
    rows: Rows,
) {
    if let Some((text, user)) = clause(visibility, alias, rows) {
        sql.push_str(&text);
        binds.extend(user);
    }
}

/// Append the condition to a [`Statement`].
pub(crate) fn bind_item_seen<'q, DB: Backend>(
    statement: &mut Statement<'q, DB>,
    visibility: MediaVisibility,
    alias: &str,
    rows: Rows,
) -> Result<(), DbError>
where
    for<'x> i64: Encode<'x, DB> + Type<DB>,
{
    let Some((text, user)) = clause(visibility, alias, rows) else {
        return Ok(());
    };
    match (text.split_once('?'), user) {
        (Some((head, tail)), Some(user)) => {
            statement.push(head).bind(user)?.push(tail);
        }
        _ => {
            statement.push(&text);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use crate::ids::UserId;
    use sqlx::Sqlite;

    async fn plan(visibility: MediaVisibility, rows: Rows, from: &str) -> Vec<String> {
        let pool = crate::open_memory().await.unwrap();
        crate::migrate(&pool).await.unwrap();
        let mut statement = Statement::<Sqlite>::new(&format!(
            "EXPLAIN QUERY PLAN SELECT resource.id FROM {from}"
        ));
        bind_item_seen(&mut statement, visibility, "resource", rows).unwrap();
        let (sql, arguments) = statement.into_parts();
        let steps: Vec<(i64, i64, i64, String)> = sqlx::query_as_with(&sql, arguments)
            .fetch_all(&pool)
            .await
            .unwrap();
        steps.into_iter().map(|step| step.3).collect()
    }

    /// A list asks once which media are hidden, through the index on `is_public`: a public archive
    /// has no such item, so its lists read no item at all.
    #[tokio::test]
    async fn a_list_reads_the_hidden_items_once_and_no_other() {
        for user in [None, Some(UserId(1))] {
            let steps = plan(
                MediaVisibility::Actor(user),
                Rows::List,
                "media JOIN resource ON resource.id = media.id WHERE 1 = 1",
            )
            .await;
            assert!(
                steps.iter().any(|step| step.starts_with("LIST SUBQUERY")),
                "{user:?}: {steps:#?}"
            );
            assert!(
                steps
                    .iter()
                    .any(|step| step.starts_with("SEARCH media_item USING")
                        && step.contains("(is_public=?)")),
                "{user:?}: {steps:#?}"
            );
            assert!(
                !steps.iter().any(|step| step.starts_with("CORRELATED")),
                "{user:?}: {steps:#?}"
            );
        }
    }

    /// A read of a few rows looks up the item of each, and never reads the private items.
    #[tokio::test]
    async fn a_named_row_looks_up_its_own_item() {
        for user in [None, Some(UserId(1))] {
            let steps = plan(
                MediaVisibility::Actor(user),
                Rows::Named,
                "resource WHERE resource.id = 1",
            )
            .await;
            for alias in ["item_media", "media_item"] {
                let by_id = format!("SEARCH {alias} USING INTEGER PRIMARY KEY (rowid=?)");
                assert!(steps.contains(&by_id), "{user:?}: {steps:#?}");
            }
        }
    }
}
