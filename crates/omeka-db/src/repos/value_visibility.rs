//! Upstream `ValueVisibilityFilter` (`application/src/Db/Filter/ValueVisibilityFilter.php`) as one
//! SQL condition on a `value` alias.
//!
//! Upstream enables that filter on the entity manager (`EntityManagerFactory`), so it joins every
//! statement that reads `value`: documents, reverse references, the property search and every count.
//! A caller with `view-all` sees every value, a signed-in caller also sees every value on the
//! resources they own, and everyone else sees public values only. Every statement here that reads
//! `value` for a caller renders this condition, so the rule has one spelling.
//!
//! A resource's stored `title` is a copy of its first title value (`ResourceTitleHydrator`), so a
//! statement that reads `resource.title` for a caller asks [`bind_title_visible`] whether that copy
//! came from a value the caller may see. A statement that asks it of the whole table uses
//! [`bind_title_visible_by_set`]. The tests below hold the two to one answer.

use sqlx::{Encode, Type};

use super::{MediaVisibility, Statement};
use crate::DbError;
use crate::backend::Backend;

/// The unary plus, here and on the title property below, is deliberate: it stops SQLite from
/// answering through `ix_value_is_public` or `ix_value_property_id`. Without planner statistics
/// SQLite ranks those level with `ix_value_resource_id`, then reads every public value, or every
/// title, once per resource. The plus changes no result, and MySQL drops it when it parses.
///
/// The condition, led by ` AND `, and the owner id its one placeholder binds; `None` for
/// `view-all`, which sees every value.
fn clause(visibility: MediaVisibility, alias: &str) -> Option<(String, Option<i64>)> {
    match visibility {
        MediaVisibility::All => None,
        MediaVisibility::Actor(None) => Some((format!(" AND +{alias}.is_public = 1"), None)),
        MediaVisibility::Actor(Some(user)) => Some((
            format!(
                " AND ({alias}.is_public = 1 OR EXISTS (SELECT 1 FROM resource value_owner \
                 WHERE value_owner.id = {alias}.resource_id AND value_owner.owner_id = ?))"
            ),
            Some(user.0 as i64),
        )),
    }
}

/// Append the condition to SQL whose binds are collected beside it, in clause order.
pub(crate) fn push_value_visibility(
    sql: &mut String,
    binds: &mut Vec<i64>,
    visibility: MediaVisibility,
    alias: &str,
) {
    if let Some((text, owner)) = clause(visibility, alias) {
        sql.push_str(&text);
        binds.extend(owner);
    }
}

/// Append the condition to a [`Statement`].
pub(crate) fn bind_value_visibility<DB: Backend>(
    statement: &mut Statement<DB>,
    visibility: MediaVisibility,
    alias: &str,
) -> Result<(), DbError>
where
    for<'x> i64: Encode<'x, DB> + Type<DB>,
{
    let Some((text, owner)) = clause(visibility, alias) else {
        return Ok(());
    };
    match (text.split_once('?'), owner) {
        (Some((head, tail)), Some(owner)) => {
            statement.push(head).bind(owner)?.push(tail);
        }
        _ => {
            statement.push(&text);
        }
    }
    Ok(())
}

/// The title property of the resource alias: its template's, else `dcterms:title`
/// (`ResourceTitleHydrator::hydrate`).
pub(crate) fn title_property(resource: &str) -> String {
    format!(
        "COALESCE((SELECT title_template.title_property_id FROM resource_template title_template \
         WHERE title_template.id = {resource}.resource_template_id), \
         (SELECT p.id FROM property p JOIN vocabulary vocab ON vocab.id = p.vocabulary_id \
         WHERE vocab.prefix = 'dcterms' AND p.local_name = 'title'))"
    )
}

/// Append ` AND <the resource alias's stored title may be shown to the caller>`: a public
/// value of the title property holds it, no private value of the resource does, or they own the
/// resource.
///
/// The private value is looked for under every property. The title property can change after the
/// title was stored, with the resource's template or in it, and a title that came from a private
/// value stays private.
pub(crate) fn bind_title_visible<DB: Backend>(
    statement: &mut Statement<DB>,
    visibility: MediaVisibility,
    resource: &str,
) -> Result<(), DbError>
where
    for<'x> i64: Encode<'x, DB> + Type<DB>,
{
    let MediaVisibility::Actor(user) = visibility else {
        return Ok(());
    };
    let property = title_property(resource);
    statement.push(&format!(
        " AND (NOT EXISTS (SELECT 1 FROM value title_any WHERE title_any.resource_id = {resource}.id \
         AND title_any.value = {resource}.title AND +title_any.is_public = 0) \
         OR EXISTS (SELECT 1 FROM value title_seen WHERE title_seen.resource_id = {resource}.id \
         AND title_seen.value = {resource}.title AND +title_seen.property_id = {property} \
         AND +title_seen.is_public = 1)"
    ));
    if let Some(user) = user {
        statement
            .push(&format!(" OR {resource}.owner_id = "))
            .bind(user.0 as i64)?;
    }
    statement.push(")");
    Ok(())
}

/// [`bind_title_visible`] for a search, which asks it of every resource and once per property row.
///
/// A correlated subquery opens its tables again for each resource, and in SQLite opening a table
/// costs more the more tables the statement already has open, so each row made every other row
/// slower. Here each row reads one set, once: the resources whose title is hidden from the caller.
/// Such a title is held by a private value and by no public one of the title property, and the
/// caller does not own the resource. A title no value holds is in no such set, so it is visible.
///
/// `held.resource_id` is never null, so `NOT IN` is never unknown. The joined template stands for
/// [`title_property`], which here would be a subquery per value. The plus signs keep SQLite on
/// `ix_value_resource_id` for `shown`, as in [`clause`].
pub(crate) fn bind_title_visible_by_set<DB: Backend>(
    statement: &mut Statement<DB>,
    visibility: MediaVisibility,
    resource: &str,
) -> Result<(), DbError>
where
    for<'x> i64: Encode<'x, DB> + Type<DB>,
{
    let MediaVisibility::Actor(user) = visibility else {
        return Ok(());
    };
    statement.push(&format!(
        " AND {resource}.id NOT IN (SELECT held.resource_id FROM value held \
         JOIN resource titled ON titled.id = held.resource_id AND held.value = titled.title \
         LEFT JOIN resource_template template ON template.id = titled.resource_template_id \
         LEFT JOIN value shown ON shown.resource_id = held.resource_id \
         AND shown.value = titled.title AND +shown.is_public = 1 \
         AND +shown.property_id = COALESCE(template.title_property_id, \
         (SELECT p.id FROM property p JOIN vocabulary vocab ON vocab.id = p.vocabulary_id \
         WHERE vocab.prefix = 'dcterms' AND p.local_name = 'title')) \
         WHERE held.is_public = 0 AND shown.id IS NULL"
    ));
    if let Some(user) = user {
        statement
            .push(" AND (titled.owner_id IS NULL OR titled.owner_id <> ")
            .bind(user.0 as i64)?
            .push(")");
    }
    statement.push(")");
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::collections::BTreeSet;

    use sqlx::{Sqlite, SqlitePool};

    use super::*;
    use crate::ids::UserId;
    use crate::{migrate, open_memory};

    const AUTHOR: i64 = 1;
    const OTHER: i64 = 2;
    /// `dcterms:title`, the property a template may name in its place, and one nothing names.
    const TITLE: i64 = 1;
    const NAME: i64 = 2;
    const NOTE: i64 = 3;

    async fn insert(pool: &SqlitePool, table: &str, columns: &str, rows: &[String]) {
        for rows in rows.chunks(500) {
            let rows = rows.join(", ");
            let sql = format!("INSERT INTO {table} ({columns}) VALUES {rows}");
            sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
                .execute(pool)
                .await
                .expect(&sql);
        }
    }

    /// Every set of up to three different values out of: each property, private or public, with the
    /// title or the title in another case.
    fn value_sets() -> Vec<Vec<(i64, i64, &'static str)>> {
        let mut kinds = Vec::new();
        for property in [TITLE, NAME, NOTE] {
            for is_public in [0, 1] {
                for text in ["Bronze", "bronze"] {
                    kinds.push((property, is_public, text));
                }
            }
        }
        let mut sets = vec![Vec::new()];
        for kind in kinds {
            let grown: Vec<_> = sets
                .iter()
                .filter(|set| set.len() < 3)
                .map(|set| [set.as_slice(), &[kind]].concat())
                .collect();
            sets.extend(grown);
        }
        sets
    }

    /// One resource per value set, title, owner and template. Each is inserted with the answer the
    /// rule gives for the author, for the other person and for a visitor.
    async fn fill(pool: &SqlitePool, prefix: &str) -> [BTreeSet<i64>; 3] {
        for user in [AUTHOR, OTHER] {
            let row = format!("({user}, 'u{user}@example.org', 'u', '2026-01-01', 'author', 1)");
            let columns = "id, email, name, created, role, is_active";
            insert(pool, "user", columns, &[row]).await;
        }
        let row = format!("(1, 'http://example.org/', '{prefix}', 'v')");
        let columns = "id, namespace_uri, prefix, label";
        insert(pool, "vocabulary", columns, &[row]).await;
        for (id, name) in [(TITLE, "title"), (NAME, "name"), (NOTE, "note")] {
            let row = format!("({id}, 1, '{name}', 'p')");
            let columns = "id, vocabulary_id, local_name, label";
            insert(pool, "property", columns, &[row]).await;
        }
        let rows = ["(1, NULL, 'plain')", "(2, 2, 'named')"].map(str::to_string);
        let columns = "id, title_property_id, label";
        insert(pool, "resource_template", columns, &rows).await;
        let mut seen: [BTreeSet<i64>; 3] = Default::default();
        let (mut id, mut resources, mut values) = (0, Vec::new(), Vec::new());
        for set in value_sets() {
            for title in [Some("Bronze"), None] {
                for owner in [Some(AUTHOR), None] {
                    for template in [None, Some(1), Some(2)] {
                        id += 1;
                        let null = || "NULL".to_string();
                        resources.push(format!(
                            "({id}, {}, {}, {}, 1, '2026-01-01', 'Omeka\\Entity\\Item')",
                            title.map_or_else(null, |title| format!("'{title}'")),
                            owner.map_or_else(null, |owner| owner.to_string()),
                            template.map_or_else(null, |template| template.to_string()),
                        ));
                        for (property, is_public, text) in &set {
                            values.push(format!(
                                "({id}, {property}, 'literal', '{text}', {is_public})"
                            ));
                        }
                        let property = match template {
                            Some(2) => Some(NAME),
                            _ => (prefix == "dcterms").then_some(TITLE),
                        };
                        let holders = || set.iter().filter(|value| Some(value.2) == title);
                        let public = holders().all(|value| value.1 == 1)
                            || holders().any(|value| Some(value.0) == property && value.1 == 1);
                        for (caller, seen) in seen.iter_mut().enumerate() {
                            if public || (caller == 0 && owner == Some(AUTHOR)) {
                                seen.insert(id);
                            }
                        }
                    }
                }
            }
        }
        let columns =
            "id, title, owner_id, resource_template_id, is_public, created, resource_type";
        insert(pool, "resource", columns, &resources).await;
        let columns = "resource_id, property_id, type, value, is_public";
        insert(pool, "value", columns, &values).await;
        seen
    }

    async fn ids(pool: &SqlitePool, statement: Statement<Sqlite>) -> BTreeSet<i64> {
        let (sql, arguments) = statement.into_parts();
        sqlx::query_scalar_with(sql, arguments)
            .fetch_all(pool)
            .await
            .unwrap()
            .into_iter()
            .collect()
    }

    /// The rule for a stored title is written twice, once for a few resources and once for a search.
    #[tokio::test]
    async fn both_forms_of_the_title_rule_give_the_same_answer() {
        // Without `dcterms:title` a template that names no title property has none.
        for prefix in ["dcterms", "other"] {
            let pool = open_memory().await.unwrap();
            migrate(&pool).await.unwrap();
            let [author, other, visitor] = fill(&pool, prefix).await;
            assert!(visitor.len() < author.len(), "some titles are private");
            let actor = |id: i64| MediaVisibility::Actor(Some(UserId(id as u64)));
            let every = ids(&pool, Statement::new("SELECT id FROM resource")).await;
            for (visibility, seen) in [
                (actor(AUTHOR), author),
                (actor(OTHER), other),
                (MediaVisibility::Actor(None), visitor),
                (MediaVisibility::All, every),
            ] {
                let head = "SELECT r.id FROM resource r WHERE 1 = 1";
                let mut few = Statement::<Sqlite>::new(head);
                bind_title_visible(&mut few, visibility, "r").unwrap();
                assert!(
                    ids(&pool, few).await == seen,
                    "{prefix}, {visibility:?}, a few"
                );
                let mut search = Statement::<Sqlite>::new(head);
                bind_title_visible_by_set(&mut search, visibility, "r").unwrap();
                assert!(
                    ids(&pool, search).await == seen,
                    "{prefix}, {visibility:?}, a search"
                );
            }
        }
    }
}
