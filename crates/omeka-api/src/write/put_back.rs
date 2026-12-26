//! `POST /api/romeka/items/{id}/history/{entry}/put-back`: one field of an item as it was before
//! one change of its history. The body names the change: `{field, property_id}`, the property for
//! `values` only. Upstream has no such route.
//!
//! The stored entry holds what a client cannot send back: a data type nobody registers, and the
//! owner, class and visibility of a note. So the values come from the entry itself. The caller
//! puts back the values they read in the history. A value and a part of a note they do not read
//! stay as they are now, as in an item update ([`super::stored`]). A note the change did not touch
//! goes on as it is now, with what people wrote in it since.
//!
//! The other fields are one member of an item `PATCH`, with its checks.
//!
//! The caller is one who may edit the item; the write is an edit and records its own entry.

use std::collections::BTreeSet;

use omeka_db::ids::{ItemId, PropertyId, ResourceId};
use omeka_db::repos::{ItemHistoryRepo, ItemRepo, MediaVisibility, RelationRepo, ValueRepo};
use omeka_db::rows::{BeforeImage, FieldChange, ImageNote, ImageValue, ValueContent, ValueRow};
use omeka_db::with_db;
use serde_json::{Map, Value, json};

use super::body::Payload;
use super::items;
use crate::errors::{ApiError, ValidationErrors};
use crate::read::item_history::{self, Names, sees_private_note, sees_private_values};
use crate::read::value_sight::ValueSight;
use crate::read::{Api, ApiResponse, db_error, not_found};

const ENTRY: &str = "Omeka\\Entity\\ItemHistory";

pub async fn put_back(
    api: &Api<'_>,
    raw_id: &str,
    raw_entry: &str,
    body: &[u8],
) -> Result<ApiResponse, ApiError> {
    let wanted = Wanted::parse(&Payload::parse(body)?)?;
    let item = item_history::editable(api, raw_id).await?;
    let missing = || not_found(ENTRY, raw_entry);
    let entry: u64 = raw_entry.parse().map_err(|_| missing())?;
    let entry = with_db!(api.pool(), |db| ItemHistoryRepo::new(db)
        .get(item.id(), entry)
        .await)
    .map_err(db_error)?
    .ok_or_else(missing)?;
    let private = sees_private_values(api.actor(), item.resource.owner_id);
    let names = Names::load(api, std::slice::from_ref(&entry), private).await?;
    let change = entry
        .changes
        .iter()
        .find(|change| wanted.is(change) && names.change(api, change).is_some())
        .ok_or_else(missing)?;
    if let FieldChange::Values {
        property,
        before,
        after,
    } = change
    {
        let back: Vec<ImageValue> = before
            .iter()
            .filter(|value| names.reads(value))
            .cloned()
            .collect();
        if back.is_empty() {
            return Err(nothing_before());
        }
        let sight = sight(api, item.id(), *property).await?;
        let values = Values {
            property: *property,
            back,
            after,
            sight: &sight,
            private,
        };
        let saved = with_db!(api.pool(), |db| ItemRepo::new(db)
            .save_values(item.id(), &items::edit_stamp(api), |now| values.over(now))
            .await)
        .map_err(db_error)?;
        if !saved {
            return Err(not_found("Omeka\\Entity\\Item", raw_id));
        }
    } else {
        let member = member(change, &names).ok_or_else(nothing_before)?;
        items::update(api, raw_id, &member, true).await?;
    }
    api.read_member("items", raw_id).await
}

/// The change a body names.
struct Wanted {
    field: String,
    property: Option<PropertyId>,
}

impl Wanted {
    fn parse(body: &Payload) -> Result<Self, ApiError> {
        const FIELDS: [&str; 6] = [
            "values",
            "visibility",
            "class",
            "template",
            "item_sets",
            "sites",
        ];
        let field = body.str_member("field").unwrap_or_default().to_string();
        let property = body
            .get("property_id")
            .and_then(Value::as_u64)
            .map(PropertyId);
        if !FIELDS.contains(&field.as_str()) {
            return Err(invalid("field", "Name the field to put back."));
        }
        if (field == "values") != property.is_some() {
            return Err(invalid(
                "property_id",
                "Name the property for `values`, and for no other field.",
            ));
        }
        Ok(Self { field, property })
    }

    fn is(&self, change: &FieldChange) -> bool {
        let (field, property) = match change {
            FieldChange::Values { property, .. } => ("values", Some(*property)),
            FieldChange::Visibility { .. } => ("visibility", None),
            FieldChange::Class { .. } => ("class", None),
            FieldChange::Template { .. } => ("template", None),
            FieldChange::ItemSets { .. } => ("item_sets", None),
            FieldChange::Sites { .. } => ("sites", None),
        };
        self.field == field && self.property == property
    }
}

fn invalid(member: &str, message: &str) -> ApiError {
    let mut errors = ValidationErrors::new();
    errors.insert(member.to_string(), vec![message.to_string()]);
    ApiError::Validation(errors)
}

/// A field that had no value is emptied in the item form.
fn nothing_before() -> ApiError {
    invalid("field", "The field had no value before this change.")
}

/// The `PATCH` body that gives a field other than the values its state before the change. A set
/// or a site the caller may not see is not named, so its link stays as it is.
fn member(change: &FieldChange, names: &Names) -> Option<Payload> {
    let one = |id: Option<u64>| id.map_or(Value::Null, |id| json!({ "o:id": id }));
    let (name, value) = match change {
        FieldChange::Values { .. } => return None,
        FieldChange::Visibility { before, .. } => ("o:is_public", Value::from((*before)?)),
        FieldChange::Class { before, .. } => ("o:resource_class", one(before.map(|id| id.0))),
        FieldChange::Template { before, .. } => ("o:resource_template", one(before.map(|id| id.0))),
        FieldChange::ItemSets { before, .. } => {
            let sets = before.iter().filter(|set| names.names_set(**set));
            ("o:item_set", sets.map(|set| one(Some(set.0))).collect())
        }
        FieldChange::Sites { before, .. } => {
            let sites = before.iter().filter(|site| names.names_site(**site));
            ("o:site", sites.map(|site| one(Some(site.0))).collect())
        }
    };
    Some(Payload::from_object(Map::from_iter([(
        name.to_string(),
        value,
    )])))
}

/// What the caller reads of the links the item holds in the property, those of the notes
/// included. A link stored after this lookup counts as one they do not read, so it stays.
async fn sight<'a>(
    api: &'a Api<'_>,
    item: ItemId,
    property: PropertyId,
) -> Result<ValueSight<'a>, ApiError> {
    let own = with_db!(api.pool(), |db| ValueRepo::new(db)
        .list_for_property(item.as_resource(), property)
        .await)
    .map_err(db_error)?;
    let notes: Vec<ResourceId> = own
        .iter()
        .filter_map(|row| row.value_annotation_id)
        .map(|id| id.as_resource())
        .collect();
    let noted = with_db!(api.pool(), |db| RelationRepo::new(db)
        .values_of(&notes, MediaVisibility::All)
        .await)
    .map_err(db_error)?;
    let link = |row: &ValueRow| row.value_resource_id;
    let links: BTreeSet<ResourceId> = own.iter().chain(&noted).filter_map(link).collect();
    ValueSight::load(api.pool(), api.actor(), links).await
}

/// The values of one property to put back.
struct Values<'a> {
    property: PropertyId,
    /// The values before the change that the caller reads.
    back: Vec<ImageValue>,
    after: &'a [ImageValue],
    sight: &'a ValueSight<'a>,
    /// Whether the caller reads the private values of the item.
    private: bool,
}

impl Values<'_> {
    /// Every value of the item, with those of the property put back.
    fn over(&self, item: &BeforeImage) -> Vec<ImageValue> {
        let now: Vec<&ImageValue> = item
            .values
            .iter()
            .filter(|value| value.content.property_id == self.property)
            .collect();
        let mut put = self.put(&now).into_iter();
        let mut left = now.len();
        let mut values = Vec::with_capacity(item.values.len());
        for value in &item.values {
            if value.content.property_id == self.property {
                left -= 1;
                values.extend(put.next());
                if left == 0 {
                    values.extend(put.by_ref());
                }
            } else {
                values.push(value.clone());
            }
        }
        values.extend(put);
        values
    }

    /// The values of the property afterwards. One the caller does not read keeps its place.
    fn put(&self, now: &[&ImageValue]) -> Vec<ImageValue> {
        let shown: Vec<&ImageValue> = now
            .iter()
            .copied()
            .filter(|value| self.reads(self.private, value))
            .collect();
        let after: Vec<&ImageValue> = self.after.iter().collect();
        let pairs = pair(&self.back, &shown)
            .into_iter()
            .zip(pair(&self.back, &after));
        let mut values = Vec::with_capacity(now.len());
        for (value, (now, after)) in self.back.iter().zip(pairs) {
            let note = match now.and_then(|at| shown[at].note.as_ref()) {
                None => value.note.clone(),
                Some(now) if after.is_some_and(|at| self.after[at].same_note(value)) => {
                    Some(now.clone())
                }
                Some(now) => self.note_over(value.note.as_ref(), now),
            };
            values.push(ImageValue {
                content: value.content.clone(),
                note,
            });
        }
        keep_places(&mut values, now.iter().copied(), |value| {
            self.reads(self.private, value)
        });
        values
    }

    /// The note `back` over the note there is now. The caller changes only the values they read,
    /// and a note that holds others stays the note it is.
    fn note_over(&self, back: Option<&ImageNote>, now: &ImageNote) -> Option<ImageNote> {
        if self.reads_all(now) {
            return back.cloned();
        }
        let private = back.is_some_and(|back| sees_private_note(self.sight.actor(), back));
        let mut values: Vec<ImageValue> = back
            .map_or(&[][..], |back| &back.values)
            .iter()
            .filter(|value| private || value.content.is_public)
            .cloned()
            .collect();
        let private = sees_private_note(self.sight.actor(), now);
        keep_places(&mut values, now.values.iter(), |value| {
            self.reads(private, value)
                && value.note.as_ref().is_none_or(|note| self.reads_all(note))
        });
        Some(ImageNote {
            details: now.details.clone(),
            values,
        })
    }

    fn reads(&self, private: bool, value: &ImageValue) -> bool {
        let link = value.content.value_resource_id;
        (private || value.content.is_public) && link.is_none_or(|link| self.sight.opens(link))
    }

    fn reads_all(&self, note: &ImageNote) -> bool {
        let private = sees_private_note(self.sight.actor(), note);
        note.values.iter().all(|value| {
            self.reads(private, value)
                && value.note.as_ref().is_none_or(|note| self.reads_all(note))
        })
    }
}

/// Add each value of `now` the caller does not read to `values`, after as many values as before.
fn keep_places<'v>(
    values: &mut Vec<ImageValue>,
    now: impl Iterator<Item = &'v ImageValue>,
    reads: impl Fn(&ImageValue) -> bool,
) {
    for (at, value) in now.enumerate() {
        if !reads(value) {
            values.insert(at.min(values.len()), value.clone());
        }
    }
}

/// For each value, the one of `others` it stands for: the same content, else the same object in
/// another type or visibility, else the one value left on each side. Each is taken once.
fn pair(values: &[ImageValue], others: &[&ImageValue]) -> Vec<Option<usize>> {
    let same_object = |one: &ValueContent, other: &ValueContent| {
        (&one.value, &one.uri, one.value_resource_id, &one.lang)
            == (
                &other.value,
                &other.uri,
                other.value_resource_id,
                &other.lang,
            )
    };
    let mut pairs: Vec<Option<usize>> = vec![None; values.len()];
    let mut free: Vec<bool> = vec![true; others.len()];
    for exact in [true, false] {
        for (value, pair) in values.iter().zip(&mut pairs) {
            if pair.is_some() {
                continue;
            }
            *pair = (0..others.len()).find(|at| {
                let other = &others[*at].content;
                free[*at]
                    && if exact {
                        *other == value.content
                    } else {
                        same_object(&value.content, other)
                    }
            });
            if let Some(at) = *pair {
                free[at] = false;
            }
        }
    }
    let mut waiting = pairs.iter_mut().filter(|pair| pair.is_none());
    let mut left = (0..others.len()).filter(|at| free[*at]);
    if let (Some(pair), None, Some(at), None) =
        (waiting.next(), waiting.next(), left.next(), left.next())
    {
        *pair = Some(at);
    }
    pairs
}
