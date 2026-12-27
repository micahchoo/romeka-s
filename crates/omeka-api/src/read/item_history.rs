//! `GET /api/romeka/items/{id}/history`: who changed what on one item, newest first. Upstream
//! has no such route.
//!
//! Only a caller who may edit the item reads its history: the item `PUT`'s checks. A missing item
//! and one the caller may not see are the same 404; an item the caller sees but may not edit is
//! the 403 the edit would answer. Inside an entry the caller sees only what the item page shows
//! them: a private value only under [`sees_private_values`], and an item set, site or linked
//! resource only when they may see it, by the title its own document shows them. A field that is
//! then the same before and after is left out, and an entry left with no field is too.
//!
//! An item set that is no longer in place still names itself in a change, with `state`: a set
//! in the trash (`"trash"`) to a caller who could see it before its delete, with its title unless
//! it stood only in a private value they could not see; a set deleted for good (`"deleted"`) with
//! no title, to a caller with `view-all` only, from whom nothing is hidden. To everyone else a
//! deleted set and a hidden one are the same: left out.
//!
//! Each value carries the members the item write reads (`type`, `property_id`, `@value`, `@id`,
//! `o:label`, `value_resource_id`, `@language`/`o:lang`, `is_public`), and its note under
//! `@annotation`, by term. Of a note the caller reads what the item page shows: its public
//! values, and its private ones only under [`sees_private_values`] for the owner of the note. An
//! entry stored before entries named that owner shows them to `view-all` only.
//!
//! "Put this value back" is [`crate::write::put_back`].

use std::collections::{BTreeMap, BTreeSet};

use omeka_db::ids::{
    ClassId, ItemId, ItemSetId, PropertyId, ResourceId, SiteId, TemplateId, UserId,
};
use omeka_db::repos::{
    BulkRepo, ClassRepo, ItemHistoryRepo, ItemRepo, SiteRepo, TemplateRepo, UserRepo,
};
use omeka_db::rows::{
    FieldChange, HistoryEntryRow, HistorySource, ImageNote, ImageValue, ItemRow, TrashKind,
};
use omeka_db::with_db;
use serde::Serialize;
use serde_json::{Map, Value, json};

use super::response::{ApiResponse, serialize};
use super::{Api, db_error, not_found, parse_id};
use crate::auth::Actor;
use crate::errors::ApiError;
use crate::routes::Operation;
use crate::write::access::{self, SiteRole};

const ITEM_CLASS: &str = "Omeka\\Entity\\Item";

/// The item sets of `missing`, which no resource row holds, that the caller may see named: those
/// in the trash they could see before the delete, and for `view-all` the rest, deleted for good.
async fn gone_sets(
    api: &Api<'_>,
    mut missing: BTreeSet<u64>,
) -> Result<BTreeMap<u64, GoneSet>, ApiError> {
    let mut gone = BTreeMap::new();
    if missing.is_empty() {
        return Ok(gone);
    }
    let ids: Vec<u64> = missing.iter().copied().collect();
    let trashed =
        with_db!(api.pool(), |db| BulkRepo::new(db).in_trash(&ids).await).map_err(db_error)?;
    for image in trashed {
        let Some(id) = image.root().filter(|_| image.kind == TrashKind::ItemSet) else {
            continue;
        };
        if !missing.remove(&id) {
            continue;
        }
        if api.sees(image.is_public(), image.owner()) {
            let private = sees_private_values(api.actor(), image.owner());
            let title = image
                .title()
                .filter(|title| private || !image.is_private_title(title));
            gone.insert(
                id,
                GoneSet {
                    title,
                    state: "trash",
                },
            );
        }
    }
    if api.actor().is_privileged() {
        for id in missing {
            gone.insert(
                id,
                GoneSet {
                    title: None,
                    state: "deleted",
                },
            );
        }
    }
    Ok(gone)
}

/// Upstream's `ValueVisibilityFilter` rule for one resource: a caller with `view-all` sees every
/// value, a signed-in caller sees the private values of a resource they own, everyone else sees
/// public values only. `owner` is the resource's owner now.
pub fn sees_private_values(actor: &Actor, owner: Option<UserId>) -> bool {
    actor.is_privileged() || matches!((actor.user(), owner), (Some(me), Some(owner)) if me == owner)
}

#[derive(Serialize)]
struct History {
    entries: Vec<Entry>,
}

#[derive(Serialize)]
struct Entry {
    id: u64,
    created: String,
    user: Option<Named>,
    source: Source,
    changes: Vec<Value>,
}

#[derive(Serialize)]
struct Source {
    /// `edit`, `bulk`, `import`, `bulk_undo` or `import_undo`.
    kind: &'static str,
    /// The bulk run or import, for every kind but `edit`.
    id: Option<u64>,
}

/// An item set that is in the trash or deleted for good.
struct GoneSet {
    title: Option<String>,
    /// `trash` or `deleted`.
    state: &'static str,
}

#[derive(Serialize, Clone)]
struct Named {
    id: u64,
    name: String,
}

/// The item whose history the caller may read.
pub(crate) async fn editable(api: &Api<'_>, raw_id: &str) -> Result<ItemRow, ApiError> {
    let id = ItemId(parse_id(ITEM_CLASS, raw_id)?);
    let item = with_db!(api.pool(), |db| ItemRepo::new(db).get(id).await)
        .map_err(db_error)?
        .filter(|row| api.sees(row.resource.is_public, row.resource.owner_id))
        .ok_or_else(|| not_found(ITEM_CLASS, raw_id))?;
    api.allow_write("items", Operation::Update)?;
    api.authorize_resource(ITEM_CLASS, item.resource.owner_id)?;
    Ok(item)
}

/// Whether the caller reads the private values of a note.
pub(crate) fn sees_private_note(actor: &Actor, note: &ImageNote) -> bool {
    let owner = note.details.as_ref().and_then(|details| details.owner);
    sees_private_values(actor, owner)
}

pub async fn item_history(api: &Api<'_>, raw_id: &str) -> Result<ApiResponse, ApiError> {
    let item = editable(api, raw_id).await?;
    let rows = with_db!(api.pool(), |db| ItemHistoryRepo::new(db)
        .list(item.id())
        .await)
    .map_err(db_error)?;
    let names = Names::load(
        api,
        &rows,
        sees_private_values(api.actor(), item.resource.owner_id),
    )
    .await?;
    let entries = rows
        .iter()
        .filter_map(|row| names.entry(api, row))
        .collect();
    Ok(ApiResponse::document(serialize(&History { entries })?))
}

/// The names and the visibility of everything the entries name, read once for all of them.
pub(crate) struct Names {
    private: bool,
    users: BTreeMap<UserId, String>,
    classes: BTreeMap<ClassId, String>,
    templates: BTreeMap<TemplateId, String>,
    /// The item sets and linked resources the caller may see, with their titles.
    resources: BTreeMap<u64, Option<String>>,
    /// The item sets no longer in place that the caller may still see named.
    gone_sets: BTreeMap<u64, GoneSet>,
    sites: BTreeMap<SiteId, String>,
}

impl Names {
    pub(crate) async fn load(
        api: &Api<'_>,
        rows: &[HistoryEntryRow],
        private: bool,
    ) -> Result<Self, ApiError> {
        let mut users = BTreeSet::new();
        let mut classes = BTreeSet::new();
        let mut templates = BTreeSet::new();
        let mut resources = BTreeSet::new();
        let mut sites = BTreeSet::new();
        let mut sets = BTreeSet::new();
        for row in rows {
            users.extend(row.user_id);
            for change in &row.changes {
                match change {
                    FieldChange::Values { before, after, .. } => {
                        add_links(&mut resources, before);
                        add_links(&mut resources, after);
                    }
                    FieldChange::Class { before, after } => {
                        classes.extend(before.iter().chain(after))
                    }
                    FieldChange::Template { before, after } => {
                        templates.extend(before.iter().chain(after))
                    }
                    FieldChange::ItemSets { before, after } => {
                        sets.extend(before.iter().chain(after).map(|id| id.0));
                        resources.extend(before.iter().chain(after).map(|id| id.as_resource()))
                    }
                    FieldChange::Sites { before, after } => {
                        sites.extend(before.iter().chain(after))
                    }
                    FieldChange::Visibility { .. } => {}
                }
            }
        }
        let mut names = Self {
            private,
            users: BTreeMap::new(),
            classes: BTreeMap::new(),
            templates: BTreeMap::new(),
            resources: BTreeMap::new(),
            gone_sets: BTreeMap::new(),
            sites: BTreeMap::new(),
        };
        for user in users {
            if let Some(row) =
                with_db!(api.pool(), |db| UserRepo::new(db).get(user).await).map_err(db_error)?
            {
                names.users.insert(user, row.name);
            }
        }
        for class in classes {
            if let Some(row) =
                with_db!(api.pool(), |db| ClassRepo::new(db).get(class).await).map_err(db_error)?
            {
                names.classes.insert(class, row.label);
            }
        }
        for template in templates {
            if let Some(row) = with_db!(api.pool(), |db| TemplateRepo::new(db).get(template).await)
                .map_err(db_error)?
            {
                names.templates.insert(template, row.label);
            }
        }
        let ids: Vec<ResourceId> = resources.into_iter().collect();
        names.resources = api.shown_titles(&ids).await.map_err(db_error)?;
        sets.retain(|id| !names.resources.contains_key(id));
        names.gone_sets = gone_sets(api, sets).await?;
        for site in sites {
            if let Some(row) =
                with_db!(api.pool(), |db| SiteRepo::new(db).get(site).await).map_err(db_error)?
                && sees_site(api, &row).await?
            {
                names.sites.insert(site, row.title);
            }
        }
        api.fill_catalog().await?;
        Ok(names)
    }

    /// Whether the caller may see a site.
    pub(crate) fn names_site(&self, site: SiteId) -> bool {
        self.sites.contains_key(&site)
    }

    /// Whether the caller may see an item set, or see it named.
    pub(crate) fn names_set(&self, set: ItemSetId) -> bool {
        self.resources.contains_key(&set.0) || self.gone_sets.contains_key(&set.0)
    }

    /// Whether the caller reads one value of a change.
    pub(crate) fn reads(&self, value: &ImageValue) -> bool {
        self.reads_as(self.private, value)
    }

    /// [`Self::reads`] on the item, or on a note, whose private values the caller reads or not.
    fn reads_as(&self, private: bool, value: &ImageValue) -> bool {
        (private || value.content.is_public)
            && value
                .content
                .value_resource_id
                .is_none_or(|link| self.resources.contains_key(&link.0))
    }

    /// One side of an item set change: each set the caller may see or see named.
    fn sets(&self, ids: &[ItemSetId]) -> Vec<Value> {
        ids.iter()
            .filter_map(|id| {
                if let Some(title) = self.resources.get(&id.0) {
                    return Some(json!({ "id": id.0, "title": title }));
                }
                self.gone_sets
                    .get(&id.0)
                    .map(|gone| json!({ "id": id.0, "title": gone.title, "state": gone.state }))
            })
            .collect()
    }

    fn entry(&self, api: &Api<'_>, row: &HistoryEntryRow) -> Option<Entry> {
        let changes: Vec<Value> = row
            .changes
            .iter()
            .filter_map(|change| self.change(api, change))
            .collect();
        if changes.is_empty() {
            return None;
        }
        let (kind, id) = match row.source {
            Some(HistorySource::Edit) => ("edit", None),
            Some(HistorySource::Bulk(run)) => ("bulk", Some(run.0)),
            Some(HistorySource::Import(import)) => ("import", Some(import.0)),
            Some(HistorySource::BulkUndo(run)) => ("bulk_undo", Some(run.0)),
            Some(HistorySource::ImportUndo(import)) => ("import_undo", Some(import.0)),
            None => ("other", None),
        };
        Some(Entry {
            id: row.id,
            created: row.created.format("%Y-%m-%dT%H:%M:%S+00:00").to_string(),
            user: row.user_id.and_then(|user| {
                self.users.get(&user).map(|name| Named {
                    id: user.0,
                    name: name.clone(),
                })
            }),
            source: Source { kind, id },
            changes,
        })
    }

    /// One change as the caller may see it, or `None` when what they may see did not change.
    pub(crate) fn change(&self, api: &Api<'_>, change: &FieldChange) -> Option<Value> {
        let answer = match change {
            FieldChange::Values {
                property,
                before,
                after,
            } => {
                let before = self.values(api, self.private, before);
                let after = self.values(api, self.private, after);
                if before == after {
                    return None;
                }
                let info = api.catalog().property(*property)?;
                json!({
                    "field": "values",
                    "property_id": property.0,
                    "term": info.term,
                    "label": info.label,
                    "before": before,
                    "after": after,
                })
            }
            FieldChange::Visibility { before, after } => {
                json!({ "field": "visibility", "before": before, "after": after })
            }
            FieldChange::Class { before, after } => json!({
                "field": "class",
                "before": before.map(|id| named(id.0, self.classes.get(&id))),
                "after": after.map(|id| named(id.0, self.classes.get(&id))),
            }),
            FieldChange::Template { before, after } => json!({
                "field": "template",
                "before": before.map(|id| named(id.0, self.templates.get(&id))),
                "after": after.map(|id| named(id.0, self.templates.get(&id))),
            }),
            FieldChange::ItemSets { before, after } => {
                let (before, after) = (self.sets(before), self.sets(after));
                if before == after {
                    return None;
                }
                json!({ "field": "item_sets", "before": before, "after": after })
            }
            FieldChange::Sites { before, after } => {
                let seen = |ids: &[SiteId]| -> Vec<Value> {
                    ids.iter()
                        .filter_map(|id| {
                            self.sites
                                .get(id)
                                .map(|title| json!({ "id": id.0, "title": title }))
                        })
                        .collect()
                };
                let (before, after) = (seen(before), seen(after));
                if before == after {
                    return None;
                }
                json!({ "field": "sites", "before": before, "after": after })
            }
        };
        Some(answer)
    }

    /// The values the caller may see, each in the shape the item write reads plus `display`.
    fn values(&self, api: &Api<'_>, private: bool, values: &[ImageValue]) -> Vec<Value> {
        values
            .iter()
            .filter(|value| self.reads_as(private, value))
            .map(|value| self.value(api, value))
            .collect()
    }

    /// What the caller reads of a note, by term; `None` for nothing.
    fn note(&self, api: &Api<'_>, note: &ImageNote) -> Option<Value> {
        let private = sees_private_note(api.actor(), note);
        let mut terms: Map<String, Value> = Map::new();
        for value in self.values(api, private, &note.values) {
            let property = value["property_id"].as_u64().map(PropertyId);
            let Some(info) = property.and_then(|id| api.catalog().property(id)) else {
                continue;
            };
            let list = terms
                .entry(info.term.clone())
                .or_insert_with(|| Value::Array(Vec::new()));
            if let Value::Array(list) = list {
                list.push(value);
            }
        }
        (!terms.is_empty()).then_some(Value::Object(terms))
    }

    fn value(&self, api: &Api<'_>, value: &ImageValue) -> Value {
        let content = &value.content;
        let mut out = Map::new();
        out.insert("type".into(), Value::from(content.r#type.clone()));
        out.insert("property_id".into(), Value::from(content.property_id.0));
        out.insert("is_public".into(), Value::from(content.is_public));
        let display = if let Some(target) = content.value_resource_id {
            out.insert("value_resource_id".into(), Value::from(target.0));
            let title = self.resources.get(&target.0).cloned().flatten();
            title.unwrap_or_default()
        } else if let Some(uri) = &content.uri {
            out.insert("@id".into(), Value::from(uri.clone()));
            if let Some(label) = &content.value {
                out.insert("o:label".into(), Value::from(label.clone()));
            }
            if let Some(lang) = &content.lang {
                out.insert("o:lang".into(), Value::from(lang.clone()));
            }
            content.value.clone().unwrap_or_else(|| uri.clone())
        } else {
            let text = content.value.clone().unwrap_or_default();
            out.insert("@value".into(), Value::from(text.clone()));
            if let Some(lang) = &content.lang {
                out.insert("@language".into(), Value::from(lang.clone()));
            }
            text
        };
        out.insert("display".into(), Value::from(display));
        if let Some(note) = value.note.as_ref().and_then(|note| self.note(api, note)) {
            out.insert("@annotation".into(), note);
        }
        Value::Object(out)
    }
}

/// The resources the values link to, those of their notes included.
fn add_links(links: &mut BTreeSet<ResourceId>, values: &[ImageValue]) {
    for value in values {
        links.extend(value.content.value_resource_id);
        add_links(links, value.note_values());
    }
}

fn named(id: u64, label: Option<&String>) -> Value {
    json!({ "id": id, "label": label })
}

/// Whether the caller may see a site: the admin roles, a public site, its owner, or a holder of
/// any site permission (`Actor::sees_site`).
async fn sees_site(api: &Api<'_>, site: &omeka_db::rows::SiteRow) -> Result<bool, ApiError> {
    let has_permission = match api.actor().user() {
        Some(user) => {
            let permissions = with_db!(api.pool(), |db| SiteRepo::new(db)
                .list_permissions(site.id)
                .await)
            .map_err(db_error)?;
            access::has_site_permission(&permissions, user, SiteRole::Viewer)
        }
        None => false,
    };
    Ok(api
        .actor()
        .sees_site(site.is_public, site.owner_id, has_permission))
}
