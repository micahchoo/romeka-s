//! Which items a run selects: the browse query, as the items list reads it.
//!
//! The query is the nested JSON object an item pool stores (`{"search": "x", "property":
//! [...]}`), turned into the list's parameters the way `site_items` turns a pool. A query that
//! names only `id` is a ticked list, which needs the lesser right; anything else selects every
//! item that matches. The window and the order (`page`, `per_page`, `sort_by`, `sort_order`)
//! choose no items, so they neither widen a ticked list nor narrow the selection.

use indexmap::IndexMap;
use omeka_core::permissions::Action;
use omeka_db::ids::ItemId;
use omeka_db::rows::BulkKind;
use serde_json::{Map, Value};

use crate::errors::{ApiError, ValidationErrors};
use crate::read::params::Params;
use crate::read::{Api, matching_item_ids, narrows_items};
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

/// Refuse a filter that gives the items list nothing to narrow by: it would drop out, and a change
/// meant for some items would take every one. That is a name the list does not read, and a name
/// whose value it drops (an empty list, a text where an id is wanted). Each value of a list and
/// each `property` row is asked for itself, because one that drops out of `not_item_set_id`
/// widens the selection. The items list's own reading decides, so a new filter needs no line here.
///
/// # Errors
/// A 422 that names each such filter.
pub(super) async fn check_filters(api: &Api<'_>, query: &Value) -> Result<(), ApiError> {
    let mut members = filters(query);
    // [`Scope::of`] has read the ids, and there may be thousands.
    members.remove("id");
    let mut parts: IndexMap<String, Vec<(String, String)>> = IndexMap::new();
    for (key, value) in query_pairs(&spelled_out(Value::Object(members))) {
        let end = key.find(']').map_or(key.len(), |at| at + 1);
        parts
            .entry(key[..end].to_string())
            .or_default()
            .push((key, value));
    }
    let on_a_site = parts.contains_key("site_id");
    let mut dropped = ValidationErrors::new();
    for (name, pairs) in parts {
        // The attachments are those of `site_id`'s site; alone, the filter adds nothing.
        let alone = name == "site_attachments_only" && !on_a_site;
        if alone || !narrows_items(api, &Params::from_decoded(pairs)).await? {
            let reason = format!("\"{name}\" gives the items list nothing to narrow by");
            let message = crate::messages::import_request_unreadable(reason);
            dropped.insert(name, vec![message]);
        }
    }
    if dropped.is_empty() {
        Ok(())
    } else {
        Err(ApiError::Validation(dropped))
    }
}

/// `value` with an empty text for each null and each empty list or object, which would otherwise
/// leave no trace among the parameters.
fn spelled_out(value: Value) -> Value {
    match value {
        Value::Null => Value::from(""),
        Value::Array(entries) if entries.is_empty() => Value::from(""),
        Value::Object(members) if members.is_empty() => Value::from(""),
        Value::Array(entries) => entries.into_iter().map(spelled_out).collect(),
        Value::Object(members) => members
            .into_iter()
            .map(|(key, value)| (key, spelled_out(value)))
            .collect(),
        plain => plain,
    }
}

/// The members of `query` that choose items.
fn filters(query: &Value) -> Map<String, Value> {
    query
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(key, _)| !WINDOW.contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

/// The ids `query` selects for the caller, ascending: those `GET /api/items` lists for it.
pub(super) async fn select(api: &Api<'_>, query: &Value) -> Result<Vec<ItemId>, ApiError> {
    let params = Params::from_decoded(query_pairs(&Value::Object(filters(query))));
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
}
