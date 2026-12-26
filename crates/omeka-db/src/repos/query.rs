//! The advanced search filters every resource kind shares.
//!
//! `AbstractResourceEntityAdapter::buildPropertyQuery` turns
//! `property[i][property|type|text|joiner]` into a `WHERE` over the `value`
//! table; `ItemAdapter::buildQuery` adds `item_set_id`, `not_item_set_id`,
//! `site_id`, `in_sites` and `has_media`; `ItemSetAdapter` and `MediaAdapter`
//! add their own `site_id` join. [`QueryFilter`] carries those parameters as
//! typed rows, and each kind's repository renders the ones that kind accepts
//! into SQL.
//!
//! The per-kind repositories keep their own filter structs for the parameters
//! that predate this module; a list call that passes `QueryFilter::default()`
//! behaves exactly as before.
//!
//! The clause text is identical on both backends except the `LIKE ... ESCAPE`
//! literal, which the caller's backend supplies.

use sqlx::{Encode, Type};

use super::Statement;
use super::bind_id;
use super::media_item::{Rows, bind_item_seen};
use super::value_visibility::{bind_title_visible_by_set, bind_value_visibility};
use super::work_filters::WorkFilters;
use crate::DbError;
use crate::backend::{Backend, RowTest};
use crate::ids::{ItemSetId, PropertyId, SiteId, UserId};

/// How one property row joins the row before it.
///
/// `AbstractResourceEntityAdapter::buildPropertyQuery` builds the clause as
/// `$where = row1; $where .= " OR row2"` / `" AND row3"`, so inside a group SQL's
/// own precedence applies (`AND` binds tighter than `OR`). `andWhere` then puts
/// the group in brackets, so an `or` row widens the rows and no other filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Joiner {
    #[default]
    And,
    Or,
    /// The row starts a group of its own, as `buildQuery`'s second
    /// `buildPropertyQuery` call does for `search`.
    AndGroup,
}

/// The comparison one property row applies.
///
/// The negative types (`neq`, `nin`, `nsw`, `new`, `nres`, `nex`, `ndt`) are
/// the same comparison with [`ValueQuery::negated`] set, which is how
/// `buildPropertyQuery` strips the leading `n` before its switch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchKind {
    /// `eq`: the literal, the URI or a referenced resource title equals the text.
    Eq,
    /// `in`: contains.
    In,
    /// `sw`: starts with.
    StartsWith,
    /// `ew`: ends with.
    EndsWith,
    /// `res`: the value references this resource id.
    Resource,
    /// `ex`: the resource has any value for the property.
    Exists,
    /// `dt`: the value's data type equals the text.
    DataType,
}

/// One row of `property[i][...]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValueQuery {
    /// The property id, `None` for no property narrowing. An unknown
    /// `prefix:localName` term becomes `PropertyId(0)`, which is what
    /// `buildPropertyQuery` stores when `getPropertyByTerm` returns null.
    pub property: Option<PropertyId>,
    pub kind: MatchKind,
    pub negated: bool,
    pub text: String,
    pub joiner: Joiner,
}

/// Which media rows a `has_media` test counts.
///
/// `ItemAdapter::buildQuery` joins `omeka_root.media` and the SQL visibility
/// filter turns private media into a NULL alias for a caller who may not see
/// them, so `has_media` counts only the media the caller can see.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MediaVisibility {
    /// Every media row, for a caller with `view-all`.
    #[default]
    All,
    /// Public media, or media the given user owns.
    Actor(Option<UserId>),
}

impl MediaVisibility {
    /// `ValueVisibilityFilter` on one value already read, for a caller that filters rows in
    /// memory; [`super::value_visibility`] is the same rule as SQL.
    pub fn sees_value(self, is_public: bool, resource_owner: Option<UserId>) -> bool {
        match self {
            Self::All => true,
            Self::Actor(user) => is_public || (user.is_some() && user == resource_owner),
        }
    }
}

/// The advanced search parameters shared by items, item sets and media.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct QueryFilter {
    /// The property rows, in the order the query carried them.
    pub value: Vec<ValueQuery>,
    /// `site_id`: items attached to this site, item sets assigned to it, or
    /// media of an item attached to it.
    pub site_id: Option<SiteId>,
    /// `in_sites`: items that are attached to any site (true) or to none (false).
    pub in_sites: Option<bool>,
    /// `has_media`: items with media (true) or without (false).
    pub has_media: Option<bool>,
    /// `has_media_kind`: items with a media of one of these port kind names
    /// (`MediaKind::name`). `None` adds no filter; an empty list matches no item.
    pub has_media_kind: Option<MediaKindFilter>,
    /// `site_attachments_only`: items attached to a block on a page of the
    /// `site_id` site (`ItemAdapter::buildQuery`). Only meaningful with
    /// `site_id`.
    pub site_attachments_only: bool,
    /// Who reads: the media rows the `has_media` test counts, and the values the property rows
    /// match (`ValueVisibilityFilter`, [`super::value_visibility`]).
    pub visibility: MediaVisibility,
    /// `item_set_id`: items in any of these sets.
    pub item_set_ids: Vec<ItemSetId>,
    /// `not_item_set_id`: items in none of these sets.
    pub not_item_set_ids: Vec<ItemSetId>,
    /// `id`, as the PHP integer casts of the values the query sent: items with one of these ids.
    /// `None` adds nothing; an empty list matches no row. The item and media kinds render it.
    pub ids: Option<Vec<i64>>,
    /// Romeka's own item filters, which upstream has no parameter for
    /// ([`super::work_filters`]). Only the item kind renders them.
    pub work: WorkFilters,
}

impl QueryFilter {
    /// Whether the filter adds nothing to a query.
    pub fn is_empty(&self) -> bool {
        self.value.is_empty()
            && self.site_id.is_none()
            && self.in_sites.is_none()
            && self.has_media.is_none()
            && self.has_media_kind.is_none()
            && !self.site_attachments_only
            && self.item_set_ids.is_empty()
            && self.not_item_set_ids.is_empty()
            && self.ids.is_none()
            && self.work == WorkFilters::default()
    }

    /// The additions for `ItemAdapter::buildQuery`.
    pub(crate) fn push_item<'q, DB: Backend>(
        &self,
        statement: &mut Statement<'q, DB>,
    ) -> Result<(), DbError>
    where
        for<'x> i64: Encode<'x, DB> + Type<DB>,
        for<'x> String: Encode<'x, DB> + Type<DB>,
    {
        self.push_value(statement)?;
        if let Some(ids) = &self.ids {
            push_ids(statement, ids)?;
        }
        if let Some(site_id) = self.site_id {
            statement.push(
                " AND EXISTS (SELECT 1 FROM item_site
                   WHERE item_site.item_id = resource.id AND item_site.site_id = ",
            );
            statement.bind(bind_id(site_id))?;
            statement.push(")");
            if self.site_attachments_only {
                // `ItemAdapter::buildQuery`: the item is attached to a block on
                // a page of this site.
                statement.push(
                    " AND EXISTS (SELECT 1 FROM site_block_attachment
                       JOIN site_page_block ON site_page_block.id = site_block_attachment.block_id
                       JOIN site_page ON site_page.id = site_page_block.page_id
                       WHERE site_block_attachment.item_id = resource.id
                         AND site_page.site_id = ",
                );
                statement.bind(bind_id(site_id))?;
                statement.push(")");
            }
        } else if let Some(in_sites) = self.in_sites {
            statement.push(" AND ").push(if in_sites {
                "EXISTS (SELECT 1 FROM item_site WHERE item_site.item_id = resource.id)"
            } else {
                "NOT EXISTS (SELECT 1 FROM item_site WHERE item_site.item_id = resource.id)"
            });
        }
        // The item is the row itself, which its list tests, so only the media's own half of its
        // visibility is asked here.
        if let Some(has_media) = self.has_media {
            statement
                .push(" AND ")
                .push(if has_media { "EXISTS" } else { "NOT EXISTS" })
                .push(
                    " (SELECT 1 FROM media
                       JOIN resource mr ON mr.id = media.id
                       WHERE media.item_id = resource.id",
                );
            push_row_visibility(statement, self.visibility, "mr")?;
            statement.push(")");
        }
        if let Some(kinds) = &self.has_media_kind {
            statement.push(
                " AND EXISTS (SELECT 1 FROM media
                   JOIN resource mr ON mr.id = media.id
                   WHERE media.item_id = resource.id",
            );
            push_row_visibility(statement, self.visibility, "mr")?;
            push_media_kind(statement, kinds)?;
            statement.push(")");
        }
        push_item_sets(statement, "item_item_set.item_id = resource.id", self)?;
        self.work.push(statement)
    }

    /// The additions for `ItemSetAdapter::buildQuery`.
    pub(crate) fn push_item_set<'q, DB: Backend>(
        &self,
        statement: &mut Statement<'q, DB>,
    ) -> Result<(), DbError>
    where
        for<'x> i64: Encode<'x, DB> + Type<DB>,
        for<'x> String: Encode<'x, DB> + Type<DB>,
    {
        // `AbstractResourceEntityAdapter::buildQuery` reads `property[i]` for item sets as for
        // items and media.
        self.push_value(statement)?;
        if let Some(site_id) = self.site_id {
            statement.push(
                " AND EXISTS (SELECT 1 FROM site_item_set
                   WHERE site_item_set.item_set_id = resource.id
                     AND site_item_set.site_id = ",
            );
            statement.bind(bind_id(site_id))?;
            statement.push(")");
        } else if let Some(in_sites) = self.in_sites {
            statement.push(" AND ").push(if in_sites {
                "EXISTS (SELECT 1 FROM site_item_set WHERE site_item_set.item_set_id = resource.id)"
            } else {
                "NOT EXISTS (SELECT 1 FROM site_item_set WHERE site_item_set.item_set_id = resource.id)"
            });
        }
        Ok(())
    }

    /// The additions for `MediaAdapter::buildQuery`. Media carries no property
    /// rows of its own, but `AbstractResourceEntityAdapter::buildQuery` gives
    /// media the same `search` and property handling its parent has.
    pub(crate) fn push_media<'q, DB: Backend>(
        &self,
        statement: &mut Statement<'q, DB>,
    ) -> Result<(), DbError>
    where
        for<'x> i64: Encode<'x, DB> + Type<DB>,
        for<'x> String: Encode<'x, DB> + Type<DB>,
    {
        self.push_value(statement)?;
        if let Some(ids) = &self.ids {
            push_ids(statement, ids)?;
        }
        if let Some(site_id) = self.site_id {
            statement.push(
                " AND EXISTS (SELECT 1 FROM item_site
                   WHERE item_site.item_id = media.item_id AND item_site.site_id = ",
            );
            statement.bind(bind_id(site_id))?;
            statement.push(")");
        }
        Ok(())
    }

    /// The `value` table clause from the property rows.
    fn push_value<'q, DB: Backend>(&self, statement: &mut Statement<'q, DB>) -> Result<(), DbError>
    where
        for<'x> i64: Encode<'x, DB> + Type<DB>,
        for<'x> String: Encode<'x, DB> + Type<DB>,
    {
        let mut before = 0;
        for group in self
            .value
            .chunk_by(|_, next| next.joiner != Joiner::AndGroup)
        {
            // Without an `or` the brackets change nothing, so the SQL goes without them.
            let has_or = group.iter().skip(1).any(|row| row.joiner == Joiner::Or);
            statement.push(if has_or { " AND (" } else { " AND " });
            for (index, row) in group.iter().enumerate() {
                if index > 0 {
                    statement.push(if row.joiner == Joiner::Or {
                        " OR "
                    } else {
                        " AND "
                    });
                }
                // A positive row keeps the comparison in the subquery's `WHERE`; a
                // negative row puts the same comparison there under `NOT IN`,
                // which is `buildPropertyQuery`'s `LEFT JOIN ... WHERE alias.id IS
                // NULL` for a row that must not have such a value. `value.resource_id`
                // is never null, so `NOT IN` keeps every such row. The subquery names
                // no outer column, so it runs once and not once per resource.
                // A row beside an `or` never becomes a join, so it does not count.
                let test = if has_or {
                    RowTest::InSet
                } else {
                    before += 1;
                    DB::row_test(before - 1)
                };
                let in_set = if row.negated {
                    "resource.id NOT IN (SELECT v.resource_id FROM value v WHERE 1 = 1"
                } else {
                    "resource.id IN (SELECT v.resource_id FROM value v WHERE 1 = 1"
                };
                let one_by_one = "(SELECT 1 FROM value v WHERE v.resource_id = resource.id";
                push_row_test(statement, test, in_set, one_by_one);
                if let Some(property) = row.property {
                    statement.push(" AND v.property_id = ");
                    statement.bind(bind_id(property))?;
                }
                bind_value_visibility(statement, self.visibility, "v")?;
                push_predicate(statement, row, self.visibility)?;
                // The `LIMIT` stops the servers from turning this form into a join too.
                let one_by_one = if row.negated {
                    " LIMIT 1) IS NULL"
                } else {
                    " LIMIT 1) = 1"
                };
                push_row_test(statement, test, ")", one_by_one);
            }
            if has_or {
                statement.push(")");
            }
        }
        Ok(())
    }
}

/// One half of a property row's subquery, written as `test` says. MySQL runs the text in
/// `/*!50700 */` and MariaDB the text in `/*M! */`, so the text need not know the server.
fn push_row_test<DB: Backend>(
    statement: &mut Statement<'_, DB>,
    test: RowTest,
    in_set: &str,
    one_by_one: &str,
) {
    match test {
        RowTest::InSet => statement.push(in_set),
        RowTest::OneByOne => statement.push(one_by_one),
        RowTest::InSetOnMariaDb => statement
            .push("/*!50700 ")
            .push(one_by_one)
            .push(" */ /*M! ")
            .push(in_set)
            .push(" */"),
    };
}

/// `resource.id` is one of `ids`.
pub(super) fn push_ids<'q, DB: Backend>(
    statement: &mut Statement<'q, DB>,
    ids: &[i64],
) -> Result<(), DbError>
where
    for<'x> i64: Encode<'x, DB> + Type<DB>,
{
    // The leading NULL keeps an empty list valid SQL; it never equals an id.
    statement.push(" AND resource.id IN (NULL");
    for id in ids {
        statement.push(", ");
        statement.bind(*id)?;
    }
    statement.push(")");
    Ok(())
}

/// `Actor::sees_resource` as SQL on the alias that carries a resource's `is_public` and
/// `owner_id`.
pub(super) fn push_row_visibility<'q, DB: Backend>(
    statement: &mut Statement<'q, DB>,
    visibility: MediaVisibility,
    alias: &str,
) -> Result<(), DbError>
where
    for<'x> i64: Encode<'x, DB> + Type<DB>,
{
    match visibility {
        MediaVisibility::All => {}
        MediaVisibility::Actor(owner) => {
            statement.push(" AND (").push(alias).push(".is_public = 1");
            if let Some(owner) = owner {
                statement
                    .push(" OR ")
                    .push(alias)
                    .push(".owner_id = ")
                    .bind(bind_id(owner))?;
            }
            statement.push(")");
        }
    }
    Ok(())
}

/// A filter on the port's media kind: the kind names to keep, and the stored
/// facts `MediaKind::of` reads, so the clause applies the same table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaKindFilter {
    pub names: Vec<String>,
    pub local_image_types: Vec<String>,
    pub office_document_types: Vec<String>,
    pub office_document_extensions: Vec<String>,
}

/// `romeka_kind` and `has_media_kind`: the port's media kind as the wire names
/// it, rendered as a `CASE` over the `media` columns.
///
/// Each branch is one row of `omeka_media::kind::MediaKind::of`, in the order
/// that table applies them, so `other-file` is the `ELSE`. The clause is built
/// here because this crate is the only one that writes SQL;
/// `crates/omeka-server/tests/kind_on_wire.rs` reads every corpus file through
/// the API and asserts the filter finds exactly the documents whose `o:kind`
/// names it, so the mirror cannot drift unseen.
pub(crate) fn push_media_kind<'q, DB: Backend>(
    statement: &mut Statement<'q, DB>,
    filter: &MediaKindFilter,
) -> Result<(), DbError>
where
    for<'x> String: Encode<'x, DB> + Type<DB>,
{
    let names = &filter.names;
    if names.is_empty() {
        statement.push(" AND 1 = 0");
        return Ok(());
    }
    statement.push(
        " AND (CASE
           WHEN media.ingester = 'iiif' THEN 'iiif-image'
           WHEN media.ingester = 'iiif_presentation' THEN 'iiif-presentation'
           WHEN media.renderer IN ('youtube', 'oembed', 'html') THEN 'embed'
           WHEN media.renderer = 'file' AND media.has_thumbnails = 1
             AND media.media_type IN (",
    );
    // The display image types, bound from the caller, so a new image format changes one list.
    if filter.local_image_types.is_empty() {
        statement.push("NULL");
    }
    for (index, media_type) in filter.local_image_types.iter().enumerate() {
        if index > 0 {
            statement.push(", ");
        }
        statement.bind(media_type.clone())?;
    }
    statement.push(
        ") THEN 'local-image'
           WHEN media.renderer = 'file' AND media.media_type = 'application/pdf' THEN 'pdf'
           WHEN media.renderer = 'file'
             AND media.media_type IN ('model/gltf-binary', 'model/gltf+json') THEN 'model-3d'
           WHEN media.renderer = 'file'
             AND media.media_type IN ('text/vtt', 'application/x-subrip') THEN 'captions'
           WHEN media.renderer = 'file' AND media.media_type IN (",
    );
    if filter.office_document_types.is_empty() {
        statement.push("NULL");
    }
    for (index, media_type) in filter.office_document_types.iter().enumerate() {
        if index > 0 {
            statement.push(", ");
        }
        statement.bind(media_type.clone())?;
    }
    statement.push(
        ") THEN 'document'
           WHEN media.renderer = 'file' AND media.media_type LIKE 'audio/%' THEN 'audio'
           WHEN media.renderer = 'file' AND media.media_type LIKE 'video/%' THEN 'video'
           WHEN media.renderer = 'file' AND LOWER(media.extension) IN (",
    );
    if filter.office_document_extensions.is_empty() {
        statement.push("NULL");
    }
    for (index, extension) in filter.office_document_extensions.iter().enumerate() {
        if index > 0 {
            statement.push(", ");
        }
        statement.bind(extension.clone())?;
    }
    statement.push(
        ") THEN 'document'
           ELSE 'other-file' END) IN (",
    );
    for (index, name) in names.iter().enumerate() {
        if index > 0 {
            statement.push(", ");
        }
        statement.bind(name.clone())?;
    }
    statement.push(")");
    Ok(())
}

/// The linked record in [`push_predicate`]: a search uses its title only for a caller who may see that
/// record, as upstream's `ResourceVisibilityFilter` does in a subquery too, and for a media only when
/// they may see its item, as the document that shows the link does. The unary plus keeps SQLite off
/// the index on `is_public`, which nearly every record matches. The lists pass their alias without it
/// and keep their plans.
fn push_linked_seen<DB: Backend>(
    statement: &mut Statement<'_, DB>,
    visibility: MediaVisibility,
) -> Result<(), DbError>
where
    for<'x> i64: Encode<'x, DB> + Type<DB>,
{
    push_row_visibility(statement, visibility, "+r2")?;
    bind_item_seen(statement, visibility, "r2", Rows::List)
}

/// The predicate of one property row, inside its `IN` subquery.
fn push_predicate<'q, DB: Backend>(
    statement: &mut Statement<'q, DB>,
    row: &ValueQuery,
    visibility: MediaVisibility,
) -> Result<(), DbError>
where
    for<'x> i64: Encode<'x, DB> + Type<DB>,
    for<'x> String: Encode<'x, DB> + Type<DB>,
{
    match row.kind {
        // `ex`: the join itself is the test, so no extra condition.
        MatchKind::Exists => {}
        MatchKind::DataType => {
            statement.push(" AND v.type = ");
            statement.bind(row.text.clone())?;
        }
        MatchKind::Resource => match row.text.trim().parse::<i64>() {
            Ok(id) => {
                statement.push(" AND v.value_resource_id = ");
                statement.bind(id)?;
            }
            // `$qb->createNamedParameter('abc')` against an integer column
            // matches nothing in MySQL, which is what this renders.
            Err(_) => {
                statement.push(" AND 1 = 0");
            }
        },
        MatchKind::Eq => {
            statement
                .push(" AND (v.value_resource_id IN (SELECT id FROM resource r2 WHERE r2.title = ");
            statement.bind(row.text.clone())?;
            push_linked_seen(statement, visibility)?;
            bind_title_visible_by_set(statement, visibility, "r2")?;
            statement.push(") OR v.value = ");
            statement.bind(row.text.clone())?;
            statement.push(" OR v.uri = ");
            statement.bind(row.text.clone())?;
            statement.push(")");
        }
        MatchKind::In | MatchKind::StartsWith | MatchKind::EndsWith => {
            let pattern = like_pattern(row.kind, &row.text);
            let escape = DB::like_escape();
            statement.push(
                " AND (v.value_resource_id IN (SELECT id FROM resource r2 WHERE r2.title LIKE ",
            );
            statement.bind(pattern.clone())?;
            statement.push(escape);
            push_linked_seen(statement, visibility)?;
            bind_title_visible_by_set(statement, visibility, "r2")?;
            statement.push(") OR v.value LIKE ");
            statement.bind(pattern.clone())?;
            statement.push(escape);
            statement.push(" OR v.uri LIKE ");
            statement.bind(pattern)?;
            statement.push(escape);
            statement.push(")");
        }
    }
    Ok(())
}

/// `buildPropertyQuery`'s `$escapeSqlLike` plus the surrounding wildcards.
fn like_pattern(kind: MatchKind, text: &str) -> String {
    let escaped = text
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    match kind {
        MatchKind::StartsWith => format!("{escaped}%"),
        MatchKind::EndsWith => format!("%{escaped}"),
        _ => format!("%{escaped}%"),
    }
}

/// The `item_set_id` and `not_item_set_id` membership clauses for items.
fn push_item_sets<'q, DB: Backend>(
    statement: &mut Statement<'q, DB>,
    join: &str,
    filter: &QueryFilter,
) -> Result<(), DbError>
where
    for<'x> i64: Encode<'x, DB> + Type<DB>,
{
    if !filter.item_set_ids.is_empty() {
        statement
            .push(" AND EXISTS (SELECT 1 FROM item_item_set WHERE ")
            .push(join)
            .push(" AND item_item_set.item_set_id IN (");
        for (index, id) in filter.item_set_ids.iter().enumerate() {
            if index > 0 {
                statement.push(", ");
            }
            statement.bind(bind_id(*id))?;
        }
        statement.push("))");
    }
    if !filter.not_item_set_ids.is_empty() {
        statement
            .push(" AND NOT EXISTS (SELECT 1 FROM item_item_set WHERE ")
            .push(join)
            .push(" AND item_item_set.item_set_id IN (");
        for (index, id) in filter.not_item_set_ids.iter().enumerate() {
            if index > 0 {
                statement.push(", ");
            }
            statement.bind(bind_id(*id))?;
        }
        statement.push("))");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use sqlx::Sqlite;

    fn item_sql(filter: &QueryFilter) -> String {
        let mut statement = Statement::<Sqlite>::new("SELECT 1");
        filter.push_item(&mut statement).unwrap();
        statement.sql().to_string()
    }

    #[test]
    fn a_search_row_is_one_contains_subquery() {
        let filter = QueryFilter {
            value: vec![ValueQuery {
                property: None,
                kind: MatchKind::In,
                negated: false,
                text: "cat".to_string(),
                joiner: Joiner::And,
            }],
            ..Default::default()
        };
        let sql = item_sql(&filter);
        assert!(
            sql.contains("resource.id IN (SELECT v.resource_id FROM value v WHERE 1 = 1"),
            "sql was {sql}"
        );
        assert!(sql.contains("v.value LIKE ? ESCAPE '\\'"), "sql was {sql}");
    }

    #[test]
    fn an_unknown_property_narrows_to_id_zero() {
        let filter = QueryFilter {
            value: vec![ValueQuery {
                property: Some(PropertyId(0)),
                kind: MatchKind::Exists,
                negated: false,
                text: String::new(),
                joiner: Joiner::And,
            }],
            ..Default::default()
        };
        let sql = item_sql(&filter);
        assert!(sql.contains("v.property_id = ?"), "sql was {sql}");
    }

    #[test]
    fn negative_rows_render_not_in() {
        let filter = QueryFilter {
            value: vec![ValueQuery {
                property: None,
                kind: MatchKind::Eq,
                negated: true,
                text: "draft".to_string(),
                joiner: Joiner::And,
            }],
            ..Default::default()
        };
        let sql = item_sql(&filter);
        assert!(
            sql.contains("resource.id NOT IN (SELECT v.resource_id FROM value v"),
            "sql was {sql}"
        );
    }

    #[test]
    fn joiners_render_between_rows_only() {
        let row = |joiner| ValueQuery {
            property: None,
            kind: MatchKind::In,
            negated: false,
            text: "x".to_string(),
            joiner,
        };
        let filter = QueryFilter {
            value: vec![row(Joiner::And), row(Joiner::Or), row(Joiner::And)],
            ..Default::default()
        };
        let sql = item_sql(&filter);
        assert_eq!(
            sql.matches("IN (SELECT v.resource_id FROM value").count(),
            3,
            "sql was {sql}"
        );
        assert_eq!(
            sql.matches(") OR resource.id IN").count(),
            1,
            "sql was {sql}"
        );
        assert_eq!(
            sql.matches(") AND resource.id IN").count(),
            1,
            "sql was {sql}"
        );
    }

    /// The SQL of forty rows that only ask for a value, every third one negated.
    fn forty_rows<DB: Backend>(joiner: Joiner) -> String
    where
        for<'x> i64: Encode<'x, DB> + Type<DB>,
        for<'x> String: Encode<'x, DB> + Type<DB>,
    {
        let filter = QueryFilter {
            value: (0..40)
                .map(|index| ValueQuery {
                    property: None,
                    kind: MatchKind::Exists,
                    negated: index % 3 == 2,
                    text: String::new(),
                    joiner,
                })
                .collect(),
            ..Default::default()
        };
        let mut statement = Statement::<DB>::new("SELECT 1");
        filter.push_item(&mut statement).unwrap();
        statement.sql().to_string()
    }

    #[test]
    fn sqlite_writes_every_property_row_as_an_in_subquery() {
        let sql = forty_rows::<Sqlite>(Joiner::And);
        assert_eq!(sql.matches("IN (SELECT v.resource_id").count(), 40);
        assert!(!sql.contains("LIMIT 1"), "sql was {sql}");
    }

    #[cfg(feature = "mysql")]
    #[test]
    fn mysql_and_mariadb_get_no_more_in_subqueries_than_they_plan_quickly() {
        use sqlx::MySql;
        for joiner in [Joiner::And, Joiner::AndGroup] {
            let sql = forty_rows::<MySql>(joiner);
            assert_eq!(sql.matches("IN (SELECT v.resource_id").count(), 15);
            assert_eq!(sql.matches("/*M! resource.id ").count(), 10);
            assert_eq!(sql.matches("/*!50700 (SELECT 1 ").count(), 10);
            assert_eq!(sql.matches("(SELECT 1 FROM value v").count(), 35);
            assert_eq!(sql.matches(" LIMIT 1) = 1").count(), 23);
            assert_eq!(sql.matches(" LIMIT 1) IS NULL").count(), 12);
        }
        // Rows beside an `or` never become joins.
        assert_eq!(
            forty_rows::<MySql>(Joiner::Or),
            forty_rows::<Sqlite>(Joiner::Or)
        );
    }

    /// The rows as letters: each property subquery is cut down to `row`.
    fn grouping(joiners: &[Joiner]) -> String {
        let filter = QueryFilter {
            value: joiners
                .iter()
                .map(|joiner| ValueQuery {
                    property: None,
                    kind: MatchKind::Exists,
                    negated: false,
                    text: String::new(),
                    joiner: *joiner,
                })
                .collect(),
            visibility: MediaVisibility::All,
            ..Default::default()
        };
        item_sql(&filter).replace(
            "resource.id IN (SELECT v.resource_id FROM value v WHERE 1 = 1)",
            "row",
        )
    }

    #[test]
    fn each_group_with_an_or_has_its_own_brackets() {
        use Joiner::{And, AndGroup, Or};
        for (joiners, sql) in [
            (&[And, Or, AndGroup][..], " AND (row OR row) AND row"),
            (
                &[And, Or, And, AndGroup, Or],
                " AND (row OR row AND row) AND (row OR row)",
            ),
            // A first row joins nothing, and a group without an `or` needs no brackets.
            (&[Or], " AND row"),
            (&[Or, And, AndGroup], " AND row AND row AND row"),
        ] {
            assert_eq!(grouping(joiners), format!("SELECT 1{sql}"), "{joiners:?}");
        }
    }

    /// SQLite picks a poor index for a subquery it runs once per resource, and opens that subquery's
    /// tables again each time. So every table a row reads is read once for the whole list, whoever
    /// asks. The one exception is `value_owner`: a single lookup by id, for a private value only.
    #[tokio::test]
    async fn a_property_row_never_reads_the_values_once_per_resource() {
        let pool = crate::open_memory().await.unwrap();
        crate::migrate(&pool).await.unwrap();
        let kinds = [
            MatchKind::Eq,
            MatchKind::In,
            MatchKind::StartsWith,
            MatchKind::EndsWith,
            MatchKind::Resource,
            MatchKind::Exists,
            MatchKind::DataType,
        ];
        let callers = [
            MediaVisibility::Actor(None),
            MediaVisibility::Actor(Some(UserId(1))),
            MediaVisibility::All,
        ];
        for (kind, visibility) in kinds
            .into_iter()
            .flat_map(|kind| callers.map(|caller| (kind, caller)))
        {
            for negated in [false, true] {
                let filter = QueryFilter {
                    value: vec![ValueQuery {
                        property: Some(PropertyId(1)),
                        kind,
                        negated,
                        text: "1".to_string(),
                        joiner: Joiner::And,
                    }],
                    visibility,
                    ..Default::default()
                };
                let mut statement = Statement::<Sqlite>::new(
                    "EXPLAIN QUERY PLAN SELECT resource.id FROM resource \
                     JOIN item ON item.id = resource.id WHERE 1 = 1",
                );
                filter.push_item(&mut statement).unwrap();
                let (sql, arguments) = statement.into_parts();
                let steps: Vec<(i64, i64, i64, String)> = sqlx::query_as_with(&sql, arguments)
                    .fetch_all(&pool)
                    .await
                    .unwrap();
                assert!(
                    steps
                        .iter()
                        .any(|step| step.3.starts_with("SEARCH v ") || step.3.starts_with("SCAN v")),
                    "a step reads the value rows: {steps:?}"
                );
                // Nearly every record is public, so that index would read nearly every record.
                assert!(
                    !steps
                        .iter()
                        .any(|step| step.3.starts_with("SEARCH r2 USING INDEX is_public")),
                    "{kind:?}, negated {negated}, {visibility:?}: {steps:?}"
                );
                for step in &steps {
                    let reads = step.3.starts_with("SEARCH ") || step.3.starts_with("SCAN ");
                    if !reads || step.3.starts_with("SEARCH value_owner ") {
                        continue;
                    }
                    let mut parent = step.1;
                    while let Some(outer) = steps.iter().find(|outer| outer.0 == parent) {
                        assert!(
                            !outer.3.contains("CORRELATED"),
                            "{kind:?}, negated {negated}, {visibility:?}, {step:?}: {steps:?}"
                        );
                        parent = outer.1;
                    }
                }
            }
        }
    }

    #[test]
    fn like_text_escapes_the_wildcards() {
        assert_eq!(like_pattern(MatchKind::In, "50%_off"), "%50\\%\\_off%");
        assert_eq!(like_pattern(MatchKind::StartsWith, "a\\b"), "a\\\\b%");
    }
}
