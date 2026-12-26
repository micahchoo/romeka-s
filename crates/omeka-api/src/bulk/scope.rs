//! Which items a run selects: the browse query, as the items list reads it.
//!
//! The query is the nested JSON object an item pool stores (`{"search": "x", "property":
//! [...]}`), turned into the list's parameters the way `site_items` turns a pool. A query that
//! names only `id` is a ticked list, which needs the lesser right; anything else selects every
//! item that matches. The window and the order (`page`, `per_page`, `sort_by`, `sort_order`)
//! choose no items, so they neither widen a ticked list nor narrow the selection.

use omeka_core::permissions::Action;
use omeka_db::ids::ItemId;
use omeka_db::rows::BulkKind;
use serde_json::{Map, Value};

use crate::errors::{ApiError, ValidationErrors};
use crate::read::params::Params;
use crate::read::{Api, matching_item_ids};
use crate::site_items::query_pairs;

/// The members of a list query that choose no items.
const WINDOW: [&str; 6] = [
    "page",
    "per_page",
    "sort_by",
    "sort_order",
    "limit",
    "offset",
];

/// The members that choose items: the filters `GET /api/items` reads (its table in `docs/api.md`,
/// which a test compares).
const FILTERS: [&str; 19] = [
    "fulltext_search",
    "has_media",
    "has_media_kind",
    "id",
    "in_sites",
    "is_public",
    "item_set_id",
    "not_item_set_id",
    "owner_id",
    "property",
    "resource_class_id",
    "resource_template_id",
    "romeka_changed_by_others_since",
    "romeka_has_resource_class",
    "romeka_no_item_set",
    "romeka_no_resource_template",
    "search",
    "site_attachments_only",
    "site_id",
];

/// The items a query selects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    /// The items a person ticked, by id.
    Ticked(Vec<ItemId>),
    /// Every item the query matches.
    Matching,
}

impl Scope {
    /// Read the scope of a browse query.
    ///
    /// # Errors
    /// A 400 for a query that is not an object, or whose `id` is not a list of ids: an empty
    /// `id` list would read as no filter and select every item.
    pub fn of(query: &Value) -> Result<Self, ApiError> {
        let Value::Object(members) = query else {
            return Err(refused("\"query\" must be an object"));
        };
        let ids = match members.get("id") {
            None => None,
            Some(ids) => Some(ids_of(ids)?),
        };
        let filters = members.keys().filter(|key| !WINDOW.contains(&key.as_str()));
        match ids {
            Some(ids) if filters.count() == 1 => Ok(Self::Ticked(ids)),
            _ => Ok(Self::Matching),
        }
    }

    /// The batch privilege the scope needs for a run of `kind`.
    #[must_use]
    pub fn right(&self, kind: BulkKind) -> Action {
        match (self, kind) {
            (Self::Ticked(_), BulkKind::Edit) => Action::BatchUpdate,
            (Self::Matching, BulkKind::Edit) => Action::BatchUpdateAll,
            (Self::Ticked(_), BulkKind::Delete) => Action::BatchDelete,
            (Self::Matching, BulkKind::Delete) => Action::BatchDeleteAll,
        }
    }
}

/// Refuse a member the items list does not read: it would drop out as a filter, and a change meant
/// for some items would take every one. A member may be written as a parameter (`item_set_id[]`).
///
/// # Errors
/// A 422 that names each such member.
pub(super) fn check_members(query: &Value) -> Result<(), ApiError> {
    let unknown: ValidationErrors = query
        .as_object()
        .into_iter()
        .flat_map(Map::keys)
        .filter(|key| {
            let name = key.split('[').next().unwrap_or_default();
            !WINDOW.contains(&name) && !FILTERS.contains(&name)
        })
        .map(|key| {
            let reason = format!("the items list has no filter \"{key}\"");
            let message = crate::messages::import_request_unreadable(reason);
            (key.clone(), vec![message])
        })
        .collect();
    if unknown.is_empty() {
        Ok(())
    } else {
        Err(ApiError::Validation(unknown))
    }
}

/// The ids `query` selects for the caller, ascending: those `GET /api/items` lists for it.
pub(super) async fn select(api: &Api<'_>, query: &Value) -> Result<Vec<ItemId>, ApiError> {
    let filters: Map<String, Value> = match query {
        Value::Object(members) => members
            .iter()
            .filter(|(key, _)| !WINDOW.contains(&key.as_str()))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect(),
        _ => Map::new(),
    };
    let params = Params::from_decoded(query_pairs(&Value::Object(filters)));
    matching_item_ids(api, &params, None).await
}

fn ids_of(value: &Value) -> Result<Vec<ItemId>, ApiError> {
    let list = value
        .as_array()
        .filter(|list| !list.is_empty())
        .ok_or_else(|| refused("\"query.id\" must be a list of item ids"))?;
    list.iter()
        .map(|id| {
            id.as_u64()
                .filter(|id| *id > 0)
                .map(ItemId)
                .ok_or_else(|| refused("\"query.id\" must be a list of item ids"))
        })
        .collect()
}

fn refused(reason: &str) -> ApiError {
    ApiError::bad_request(crate::messages::import_request_unreadable(reason))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use serde_json::json;

    use super::*;

    #[test]
    fn a_query_of_ids_alone_is_a_ticked_list_and_anything_more_matches() {
        assert_eq!(
            Scope::of(&json!({ "id": [3, 1], "sort_by": "title", "page": 2 })).unwrap(),
            Scope::Ticked(vec![ItemId(3), ItemId(1)])
        );
        for query in [
            json!({}),
            json!({ "search": "letter" }),
            json!({ "id": [3], "search": "letter" }),
        ] {
            assert_eq!(Scope::of(&query).unwrap(), Scope::Matching, "{query}");
        }
    }

    #[test]
    fn an_empty_or_malformed_id_list_is_refused_rather_than_read_as_everything() {
        for query in [
            json!({ "id": [] }),
            json!({ "id": ["3"] }),
            json!({ "id": 3 }),
            json!({ "id": [0] }),
            json!([1, 2]),
        ] {
            assert!(Scope::of(&query).is_err(), "{query}");
        }
    }

    /// A filter added to the items list and not to `FILTERS` would be refused here.
    #[test]
    fn the_members_are_the_parameters_the_items_list_reads() {
        let api = include_str!("../../../../docs/api.md");
        let table = api
            .split("List parameters (`GET /api/items`).")
            .nth(1)
            .and_then(|rest| rest.split("Request body").next())
            .unwrap();
        let mut read: Vec<&str> = table
            .lines()
            .filter_map(|line| line.strip_prefix("| `")?.split('`').next())
            .filter(|name| !WINDOW.contains(name))
            .collect();
        // Every list reads `id`, and the generated table leaves it out.
        read.push("id");
        read.sort_unstable();
        assert_eq!(read, FILTERS);
    }

    #[test]
    fn a_member_the_items_list_does_not_read_is_refused_by_name() {
        for query in [
            json!({ "id": [3], "sort_by": "title", "page": 2 }),
            json!({ "resource_class_id[]": 3, "property[0][type]": "ex" }),
        ] {
            assert!(check_members(&query).is_ok(), "{query}");
        }
        let refused = check_members(&json!({ "search": "letter", "itemSetId": 2 })).unwrap_err();
        assert_eq!(refused.status(), 422);
        let ApiError::Validation(errors) = refused else {
            panic!("{refused:?}");
        };
        assert_eq!(errors.keys().collect::<Vec<_>>(), ["itemSetId"]);
    }
}
