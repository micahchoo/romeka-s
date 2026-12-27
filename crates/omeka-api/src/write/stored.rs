//! What an update keeps of the values a resource holds.
//!
//! An update keeps the data type, the link address and the note details of values that did not
//! change. A note is a value's annotation; its details are its owner, class, template, thumbnail
//! and visibility, which a value object does not state. The body stands for the values its
//! caller reads, so a value outside that read stays as stored, in its place among the values of
//! its property. [`super::pairing`] decides which stored value each value of the body stands for.

use std::collections::{HashMap, HashSet, VecDeque};

use omeka_core::permissions::SubjectKind;
use omeka_core::value_shape::ValueShape;
use omeka_db::ids::{PropertyId, ResourceId};
use omeka_db::repos::{MediaVisibility, RelationRepo, ValueRepo};
use omeka_db::rows::{
    AnnotationTree, ImageNote, ImageValue, NewResource, ResourceRow, ValueContent, ValueRow,
    ValueTree,
};
use omeka_db::with_db;

use super::pairing::{self, Plan};
use super::resource::{self, Owned};
use super::values::{self, MAX_ANNOTATION_DEPTH, Sent, SentNote};
use crate::errors::ApiError;
use crate::read::value_sight::ValueSight;
use crate::read::{Api, db_error};

/// A stored resource and its values in id order, as an update finds them. A note is one too.
#[derive(Debug)]
pub(crate) struct Stored {
    pub row: ResourceRow,
    pub values: Vec<StoredValue>,
}

#[derive(Debug)]
pub(crate) struct StoredValue {
    pub row: ValueRow,
    /// Whether the caller's read of the resource holds the value.
    pub shown: bool,
    /// Whether the caller's read holds the values of the resource whatever their visibility.
    pub private_shown: bool,
    /// Whether the caller may open the resource the value links to. True for a value with no link.
    pub target_shown: bool,
    pub note: Option<Stored>,
}

/// The values one update writes.
pub(crate) struct Merged {
    /// The property of each value the body states.
    pub stated: Vec<PropertyId>,
    /// The values the resource holds afterwards, in order.
    pub values: Vec<ValueTree>,
}

impl Stored {
    /// `row` with no value read, for a write that keeps them all.
    pub(crate) fn unread(row: &ResourceRow) -> Self {
        Self {
            row: row.clone(),
            values: Vec::new(),
        }
    }

    /// Read the values of `row` and their notes: one statement for the values, two for each
    /// level of notes, and one for the links of a caller without `view-all`.
    pub(crate) async fn load(api: &Api<'_>, row: &ResourceRow) -> Result<Self, ApiError> {
        let own = with_db!(api.pool(), |db| ValueRepo::new(db)
            .list_for_resource(row.id)
            .await)
        .map_err(db_error)?;
        let mut read = Read::default();
        let mut next = read.add(row.id, own);
        while !next.is_empty() {
            let (rows, values) = with_db!(api.pool(), |db| {
                let repo = RelationRepo::new(db);
                match repo.resources(&next).await {
                    Ok(rows) => repo
                        .values_of(&next, MediaVisibility::All)
                        .await
                        .map(|values| (rows, values)),
                    Err(error) => Err(error),
                }
            })
            .map_err(db_error)?;
            read.notes.extend(rows.into_iter().map(|row| (row.id, row)));
            let mut by_note: HashMap<ResourceId, Vec<ValueRow>> = HashMap::new();
            for value in values {
                by_note.entry(value.resource_id).or_default().push(value);
            }
            next = by_note
                .into_iter()
                .flat_map(|(note, values)| read.add(note, values))
                .collect();
        }
        let linked = std::mem::take(&mut read.linked);
        let sight = ValueSight::load(api.pool(), api.actor(), linked).await?;
        Ok(read.build(api, &sight, row.clone()))
    }

    /// The properties of the values the caller's read holds.
    pub(crate) fn shown_properties(&self) -> Vec<PropertyId> {
        let shown = self.values.iter().filter(|value| value.shown);
        shown.map(|value| value.row.property_id).collect()
    }

    pub(crate) fn any_shown(&self) -> bool {
        self.values.iter().any(|value| value.shown)
    }

    /// Whether the caller's read holds every value, those of the notes included.
    pub(crate) fn all_shown(&self) -> bool {
        self.values
            .iter()
            .all(|value| value.shown && value.note.as_ref().is_none_or(Self::all_shown))
    }

    /// The values with their notes, as a save compares them with what is stored then.
    pub(crate) fn images(&self) -> Vec<ImageValue> {
        let image = |value: &StoredValue| {
            let note = value.note.as_ref();
            let note = note.map(|note| ImageNote::new(&note.row, note.images()));
            ImageValue::new(value.row.clone(), note)
        };
        self.values.iter().map(image).collect()
    }

    /// Every value, whatever the caller's read holds.
    pub(crate) fn into_values(self) -> Vec<ValueTree> {
        self.values.into_iter().map(StoredValue::keep).collect()
    }

    /// The note with its details and every value.
    fn keep(self) -> AnnotationTree {
        AnnotationTree {
            resource: same_resource(self.row),
            values: self.values.into_iter().map(StoredValue::keep).collect(),
        }
    }
}

impl StoredValue {
    /// The value with every column and its note.
    fn keep(self) -> ValueTree {
        ValueTree {
            content: same_content(self.row),
            annotation: self.note.map(Stored::keep),
        }
    }
}

/// What [`Stored::load`] has read, by resource.
#[derive(Default)]
struct Read {
    values: HashMap<ResourceId, Vec<ValueRow>>,
    notes: HashMap<ResourceId, ResourceRow>,
    linked: HashSet<ResourceId>,
}

impl Read {
    /// Take the values of one resource; answers the notes not read yet.
    fn add(&mut self, resource: ResourceId, values: Vec<ValueRow>) -> Vec<ResourceId> {
        self.linked
            .extend(values.iter().filter_map(|row| row.value_resource_id));
        let notes = values
            .iter()
            .filter_map(|row| row.value_annotation_id)
            .map(|id| id.as_resource())
            .filter(|id| *id != resource && !self.values.contains_key(id))
            .collect();
        self.values.insert(resource, values);
        notes
    }

    /// `row` with its values. Each note is taken once, so a loop of notes ends.
    fn build(&mut self, api: &Api<'_>, sight: &ValueSight<'_>, row: ResourceRow) -> Stored {
        let private_shown = api.sees(false, row.owner_id);
        let rows = self.values.remove(&row.id).unwrap_or_default();
        let mut values = Vec::with_capacity(rows.len());
        for value in rows {
            let target_shown = match value.value_resource_id {
                Some(id) => sight.opens(id),
                None => shape(&value) != ValueShape::Resource,
            };
            let note = value
                .value_annotation_id
                .and_then(|id| self.notes.remove(&id.as_resource()))
                .map(|note| self.build(api, sight, note));
            values.push(StoredValue {
                shown: (value.is_public || private_shown) && target_shown,
                private_shown,
                target_shown,
                note,
                row: value,
            });
        }
        Stored { row, values }
    }
}

/// The values of a body over the stored ones. `depth` is the note nesting of the resource.
pub(crate) async fn merge(
    api: &Api<'_>,
    stored: Vec<StoredValue>,
    sent: Vec<Sent>,
    depth: u8,
) -> Result<Merged, ApiError> {
    let plans = pairing::plan(&stored, &sent);
    let mut stored = stored;
    let mut notes: Vec<Option<Stored>> = stored
        .iter_mut()
        .map(|value| value.note.take_if(|_| value.shown))
        .collect();
    let mut stated = Vec::with_capacity(sent.len());
    let mut values = Vec::with_capacity(sent.len());
    for (sent, plan) in sent.into_iter().zip(plans) {
        let Plan { value, note, held } = plan;
        let content = match value.map(|at| &stored[at].row) {
            Some(row) if sent.keeps_columns(row) => ValueContent {
                is_public: sent.content.is_public,
                ..same_content(row.clone())
            },
            // `ValueHydrator` ignores a data type nobody registers.
            _ if sent.gone_list => continue,
            _ => sent.content,
        };
        stated.push(content.property_id);
        if held {
            continue;
        }
        let note = note.and_then(|at| notes[at].take());
        values.push(ValueTree {
            content,
            annotation: merge_note(api, sent.note, note, depth + 1).await?,
        });
    }
    Ok(Merged {
        stated,
        values: in_place(values, stored),
    })
}

/// The note a value carries afterwards: what the body states of it, over the stored one.
async fn merge_note(
    api: &Api<'_>,
    sent: Option<SentNote>,
    stored: Option<Stored>,
    depth: u8,
) -> Result<Option<AnnotationTree>, ApiError> {
    let (sent, stored) = match (sent, stored) {
        (None, None) => return Ok(None),
        // A read holds nothing of such a note, so a body without it says nothing about it.
        (None, Some(stored)) if depth > MAX_ANNOTATION_DEPTH || !stored.any_shown() => {
            return Ok(Some(stored.keep()));
        }
        (None, Some(stored)) => {
            let values = in_place(Vec::new(), stored.values);
            if values.is_empty() {
                return Ok(None);
            }
            let title = values::title_for(api, stored.row.resource_template_id, &values).await?;
            let resource = NewResource {
                title,
                ..same_resource(stored.row)
            };
            return Ok(Some(AnnotationTree { resource, values }));
        }
        (Some(sent), stored) => (sent, stored),
    };
    let hydrated = Box::pin(resource::hydrate_over(
        api,
        &sent.payload,
        Owned::new(SubjectKind::ValueAnnotation),
        stored,
        sent.values,
        true,
        depth,
    ))
    .await?;
    Ok(Some(AnnotationTree {
        resource: hydrated.resource,
        values: hydrated.values,
    }))
}

/// `values` with each stored value the caller's read leaves out, after as many values of its
/// property as before.
fn in_place(values: Vec<ValueTree>, stored: Vec<StoredValue>) -> Vec<ValueTree> {
    let mut before: HashMap<PropertyId, usize> = HashMap::new();
    let mut kept: Vec<Option<ValueTree>> = Vec::new();
    let mut waiting: HashMap<PropertyId, VecDeque<(usize, usize)>> = HashMap::new();
    for value in stored {
        let property = value.row.property_id;
        let count = before.entry(property).or_default();
        if !value.shown {
            let queue = waiting.entry(property).or_default();
            queue.push_back((*count, kept.len()));
            kept.push(Some(value.keep()));
        }
        *count += 1;
    }
    if kept.is_empty() {
        return values;
    }
    let mut left: HashMap<PropertyId, usize> = HashMap::new();
    for value in &values {
        *left.entry(value.content.property_id).or_default() += 1;
    }
    let mut placed: HashMap<PropertyId, usize> = HashMap::new();
    let mut all = Vec::with_capacity(values.len() + kept.len());
    for value in values {
        let property = value.content.property_id;
        let placed = placed.entry(property).or_default();
        let left = left.entry(property).or_default();
        let mut queue = waiting.get_mut(&property);
        while let Some((_, at)) = queue
            .as_mut()
            .and_then(|queue| queue.pop_front_if(|(count, _)| *count <= *placed))
        {
            all.extend(kept[at].take());
            *placed += 1;
        }
        all.push(value);
        *placed += 1;
        *left = left.saturating_sub(1);
        if *left == 0 {
            for (_, at) in queue.into_iter().flat_map(std::mem::take) {
                all.extend(kept[at].take());
            }
        }
    }
    all.extend(kept.into_iter().flatten());
    all
}

/// The shape a stored value reads as.
pub(crate) fn shape(row: &ValueRow) -> ValueShape {
    ValueShape::of(
        &row.r#type,
        row.uri.is_some(),
        row.value_resource_id.is_some(),
    )
}

fn same_content(row: ValueRow) -> ValueContent {
    ValueContent {
        property_id: row.property_id,
        value_resource_id: row.value_resource_id,
        value_annotation_id: None,
        r#type: row.r#type,
        lang: row.lang,
        value: row.value,
        uri: row.uri,
        is_public: row.is_public,
    }
}

fn same_resource(row: ResourceRow) -> NewResource {
    NewResource {
        owner_id: row.owner_id,
        resource_class_id: row.resource_class_id,
        resource_template_id: row.resource_template_id,
        thumbnail_id: row.thumbnail_id,
        title: row.title,
        is_public: row.is_public,
        created: Some(row.created),
    }
}
