//! Which stored value each value of an update's body stands for.
//!
//! A value is known by its content (property, text or URI or link, label, language), never by
//! its position: a body may hold the values in a new order, or without some of them.

use std::collections::{BTreeMap, HashMap, VecDeque};

use omeka_core::term_list;
use omeka_core::value_shape::ValueShape;
use omeka_db::ids::{PropertyId, ResourceId};
use omeka_db::rows::{ValueContent, ValueRow};

use super::stored::{Stored, StoredValue, shape};
use super::values::{Sent, SentNote};

/// The stored values, by index, that one value of the body takes from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Plan {
    /// The value it is, sent back with the content it was read with.
    pub value: Option<usize>,
    /// The value whose note it goes on with.
    pub note: Option<usize>,
    /// The resource holds the value already, outside what the caller reads.
    pub held: bool,
}

/// The content that tells two values apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Key<'a> {
    property: PropertyId,
    object: Object<'a>,
    lang: Option<&'a str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Object<'a> {
    Text(&'a str),
    Uri(&'a str, Option<&'a str>),
    Link(Option<ResourceId>),
}

/// What a read shows of a note.
type Note<'a> = Vec<(Key<'a>, bool)>;

impl<'a> Key<'a> {
    fn of_row(row: &'a ValueRow) -> Self {
        Self::new(
            row.property_id,
            shape(row),
            &row.r#type,
            [&row.value, &row.uri, &row.lang],
            row.value_resource_id,
        )
    }

    fn of_content(content: &'a ValueContent) -> Self {
        let shape = ValueShape::of(
            &content.r#type,
            content.uri.is_some(),
            content.value_resource_id.is_some(),
        );
        Self::new(
            content.property_id,
            shape,
            &content.r#type,
            [&content.value, &content.uri, &content.lang],
            content.value_resource_id,
        )
    }

    fn new(
        property: PropertyId,
        shape: ValueShape,
        data_type: &str,
        [value, uri, lang]: [&'a Option<String>; 3],
        link: Option<ResourceId>,
    ) -> Self {
        // A term list gives its values their label and language.
        let listed = term_list::list_id(data_type).is_some();
        let own = |text: &'a Option<String>| {
            let text = text.as_deref().filter(|text| !text.is_empty());
            text.filter(|_| !listed)
        };
        Self {
            property,
            object: match shape {
                ValueShape::Literal => Object::Text(value.as_deref().unwrap_or_default()),
                ValueShape::Uri => Object::Uri(uri.as_deref().unwrap_or_default(), own(value)),
                ValueShape::Resource => Object::Link(link),
            },
            // A read gives a link no language.
            lang: own(lang).filter(|_| shape != ValueShape::Resource),
        }
    }
}

fn stored_note(note: Option<&Stored>) -> Note<'_> {
    let shown = note.into_iter().flat_map(|note| &note.values);
    shown
        .filter(|value| value.shown)
        .map(|value| (Key::of_row(&value.row), value.row.is_public))
        .collect()
}

fn sent_note(note: Option<&SentNote>) -> Note<'_> {
    let values = note.into_iter().flat_map(|note| &note.values);
    values
        .map(|value| (Key::of_content(&value.content), value.content.is_public))
        .collect()
}

/// Plan every value of the body. Each stored value and each note is taken once.
pub(super) fn plan(stored: &[StoredValue], sent: &[Sent]) -> Vec<Plan> {
    let mut plans = vec![Plan::default(); sent.len()];
    if stored.is_empty() {
        return plans;
    }
    let keys: Vec<Key<'_>> = sent
        .iter()
        .map(|one| Key::of_content(&one.content))
        .collect();
    let noted = stored
        .iter()
        .any(|value| value.shown && value.note.is_some());
    let (mut stored_notes, mut sent_notes) = (Vec::new(), Vec::new());
    if noted {
        stored_notes.extend(stored.iter().map(|value| stored_note(value.note.as_ref())));
        sent_notes.extend(sent.iter().map(|one| sent_note(one.note.as_ref())));
    }
    let mut free: Vec<bool> = stored.iter().map(|value| value.shown).collect();
    // Of two values with one content, the one with the same note and visibility comes first.
    for tier in 0..3 {
        let mut waiting: HashMap<_, VecDeque<usize>> = HashMap::new();
        for (at, value) in stored.iter().enumerate().filter(|(at, _)| free[*at]) {
            let note = stored_notes.get(at).filter(|_| tier < 2);
            let public = (tier < 1).then_some(value.row.is_public);
            let same = (Key::of_row(&value.row), note, public);
            waiting.entry(same).or_default().push_back(at);
        }
        for (one, plan) in plans.iter_mut().enumerate() {
            if waiting.is_empty() || plan.value.is_some() {
                continue;
            }
            let note = sent_notes.get(one).filter(|_| tier < 2);
            let public = (tier < 1).then_some(sent[one].content.is_public);
            let taken = waiting
                .get_mut(&(keys[one], note, public))
                .and_then(VecDeque::pop_front);
            if let Some(at) = taken {
                free[at] = false;
                plan.value = Some(at);
            }
        }
    }
    let mut own: Vec<Option<usize>> = plans.iter().map(|plan| plan.value).collect();
    pair_edited(stored, sent, &free, &mut own);
    find_held(stored, sent, &keys, &mut plans);
    if noted {
        let notes = assign_notes(stored, &own, &stored_notes, &sent_notes);
        for (plan, note) in plans.iter_mut().zip(notes) {
            plan.note = note;
        }
    }
    plans
}

/// One value left on each side of a property is that value, edited.
fn pair_edited(stored: &[StoredValue], sent: &[Sent], free: &[bool], own: &mut [Option<usize>]) {
    let mut left: BTreeMap<PropertyId, (Vec<usize>, Vec<usize>)> = BTreeMap::new();
    for (one, sent) in sent.iter().enumerate() {
        if own[one].is_none() && !sent.gone_list {
            let sides = left.entry(sent.content.property_id).or_default();
            sides.0.push(one);
        }
    }
    for (at, value) in stored.iter().enumerate().filter(|(at, _)| free[*at]) {
        left.entry(value.row.property_id).or_default().1.push(at);
    }
    for sides in left.into_values() {
        if let ([one], [at]) = (sides.0.as_slice(), sides.1.as_slice()) {
            own[*one] = Some(*at);
        }
    }
}

/// A link the resource holds outside the caller's read is not added a second time, so a client
/// that sends one body again and again leaves one value.
fn find_held(stored: &[StoredValue], sent: &[Sent], keys: &[Key<'_>], plans: &mut [Plan]) {
    let mut links: HashMap<(Key<'_>, bool), usize> = HashMap::new();
    for value in stored.iter().filter(|value| !value.target_shown) {
        if value.row.is_public || value.private_shown {
            let link = (Key::of_row(&value.row), value.row.is_public);
            *links.entry(link).or_default() += 1;
        }
    }
    if links.is_empty() {
        return;
    }
    for ((sent, key), plan) in sent.iter().zip(keys).zip(plans) {
        if plan.value.is_none()
            && sent.note.is_none()
            && let Some(count) = links.get_mut(&(*key, sent.content.is_public))
            && *count > 0
        {
            *count -= 1;
            plan.held = true;
        }
    }
}

/// The stored value whose note each value of the body goes on with: its own, or the note of
/// another value of the body when the two were exchanged. A note moves whole, with its owner. It
/// does not move onto a value whose own note would then lose what the body does not state.
fn assign_notes(
    stored: &[StoredValue],
    own: &[Option<usize>],
    stored_notes: &[Note<'_>],
    sent_notes: &[Note<'_>],
) -> Vec<Option<usize>> {
    let own_note = |one: usize| own[one].filter(|at| stored[*at].note.is_some());
    let mut takes: Vec<Option<usize>> = vec![None; own.len()];
    // The value of the body each stored note belongs to, and whether some value has it now.
    let mut belongs: HashMap<usize, usize> = HashMap::new();
    let mut taken: Vec<bool> = vec![false; stored.len()];
    let mut waiting: HashMap<&Note<'_>, VecDeque<usize>> = HashMap::new();
    for one in 0..own.len() {
        let Some(at) = own_note(one) else { continue };
        belongs.insert(at, one);
        if stored_notes[at] == sent_notes[one] {
            takes[one] = Some(at);
            taken[at] = true;
        } else if !stored_notes[at].is_empty() {
            waiting.entry(&stored_notes[at]).or_default().push_back(at);
        }
    }
    for one in 0..own.len() {
        if takes[one].is_none()
            && let Some(at) = waiting
                .get_mut(&sent_notes[one])
                .and_then(VecDeque::pop_front)
        {
            takes[one] = Some(at);
            taken[at] = true;
        }
    }
    let mut check: Vec<usize> = (0..own.len()).collect();
    while let Some(one) = check.pop() {
        let (Some(at), Some(other)) = (own_note(one), takes[one]) else {
            continue;
        };
        let whole = || stored[at].note.as_ref().is_none_or(Stored::all_shown);
        if at == other || taken[at] || whole() {
            continue;
        }
        takes[one] = Some(at);
        taken[at] = true;
        taken[other] = false;
        check.extend(belongs.get(&other));
    }
    for (one, take) in takes.iter_mut().enumerate() {
        if take.is_none()
            && let Some(at) = own_note(one).filter(|at| !taken[*at])
        {
            *take = Some(at);
            taken[at] = true;
        }
    }
    takes
}
