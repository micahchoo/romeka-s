//! Value hydration for the resource-entity writes.
//!
//! `ValueHydrator::hydrate` walks every top-level key that carries an array of
//! value objects. Each object names a property (`property_id`, or `"auto"` to
//! take the term from its key), a data type (`type`, `literal` when absent),
//! and the object of the triple (`@value`, `@id`, or `value_resource_id`). An
//! object with no usable property or object is ignored, as upstream ignores an
//! invalid value. `ResourceTitleHydrator` then takes the resource title from the
//! title property's first non-empty value.
//!
//! A `type` of `customvocab:<id>` names a term list (`DataType\CustomVocab`).
//! The value keeps that name in the `type` column, and the object's own shape
//! decides what it stores: a `value_resource_id` is an item, an `@id` a URI
//! with the list's label for it, an `@value` text in the list's language. The
//! module does not check that the text or URI is one of the list's entries, and
//! neither does the port. A name whose list does not exist is ignored, as
//! `ValueHydrator` ignores a data type the manager cannot create.
//!
//! An object may also carry `@annotation` (`ValueHydrator` lines 134-153). A
//! non-empty one is hydrated as a `value_annotations` resource with its own
//! values and stored beside the value. What an update keeps of the stored
//! values and their annotations is in [`super::stored`].

use std::collections::HashMap;

use omeka_core::term_list::{self, TermList, php_trim};
use omeka_core::value::{literal_is_valid, uri_is_valid};
use omeka_core::value_shape::ValueShape;
use omeka_db::ids::{CustomVocabId, PropertyId, ResourceId, TemplateId};
use omeka_db::repos::{CustomVocabRepo, ResourceRepo, TemplateRepo, ValueRepo};
use omeka_db::rows::{ValueContent, ValueRow, ValueTree, resource_type};
use omeka_db::with_db;
use serde_json::Value;

use crate::errors::{ApiError, ValidationErrors};
use crate::messages;
use crate::read::{Api, db_error};
use crate::write::body::{self, Payload, is_numeric, ref_row};
use crate::write::stored;

/// The nesting cap the read side uses for `@annotation` (read/values.rs). A
/// write deeper than this would not survive a read, so it is not stored.
pub(crate) const MAX_ANNOTATION_DEPTH: u8 = 8;

/// The members the shared resource hydrate reads. A value annotation is a plain
/// resource of the `value_annotations` adapter.
const ANNOTATION_CONTROL: &[&str] = &[
    "o:is_public",
    "o:owner",
    "o:resource_class",
    "o:resource_template",
    "o:thumbnail",
];

/// Top-level members that are never property terms. JSON-LD keywords are
/// ignored the way upstream ignores them (it only reads the members it knows).
const JSONLD_KEYWORDS: &[&str] = &[
    "@id",
    "@type",
    "@context",
    "clear_property_values",
    "set_value_visibility",
    "convert_data_types",
];

/// Members a read answers and no write takes: what the API works out about a record. A client that
/// reads a record, changes it and sends it back sends them too, so a write ignores them. The claim
/// of a save ([`crate::revision::REPLACES`]) is here because it names no property either.
const READ_ONLY_MEMBERS: &[&str] = &[
    "@reverse",
    "thumbnail_display_urls",
    "o-cnt:characterEncoding",
    "o-cnt:chars",
    "o-module-romeka:access",
    "o-module-romeka:preview",
    crate::revision::READ,
    crate::revision::REPLACES,
];

/// One valid value object of a body.
#[derive(Debug)]
pub(crate) struct Sent {
    pub content: ValueContent,
    /// The `type` member; empty when absent.
    pub type_name: String,
    /// The type names a term list that exists.
    pub listed: bool,
    /// The type names a term list that is gone. A new value of it is ignored; a stored one stays.
    pub gone_list: bool,
    pub note: Option<SentNote>,
}

/// A non-empty `@annotation`: the body of a `value_annotations` resource.
#[derive(Debug)]
pub(crate) struct SentNote {
    pub payload: Payload,
    pub values: Vec<Sent>,
}

impl Sent {
    /// Whether the value, whose content is that of `row`, also names the data type a read of
    /// `row` names. Its columns then stay, with a type name no read gives. A term list that
    /// exists writes its own label and language.
    pub(crate) fn keeps_columns(&self, row: &ValueRow) -> bool {
        if self.listed {
            return false;
        }
        if self.type_name == row.r#type {
            return true;
        }
        if term_list::list_id(&row.r#type).is_some() {
            return false;
        }
        match stored::shape(row) {
            ValueShape::Literal => matches!(self.type_name.as_str(), "" | "literal"),
            ValueShape::Uri => self.type_name == "uri",
            ValueShape::Resource => {
                !matches!(
                    row.r#type.as_str(),
                    "resource:item" | "resource:itemset" | "resource:media"
                ) && matches!(
                    self.type_name.as_str(),
                    "resource" | "resource:itemset" | "resource:media"
                )
            }
        }
    }
}

/// The three data type shapes the port hydrates.
#[derive(Debug, Clone, PartialEq)]
enum ValueKind {
    Literal(String),
    Uri { uri: String, label: Option<String> },
    Resource(ResourceId),
}

/// Collect every value object in the body for the given resource.
///
/// A top-level key that is not a control member and not a known property term
/// is a validation error keyed by that member, and so is a term whose content is
/// no list of objects. A list with no valid value object contributes nothing.
///
/// A resource-valued object is checked against the `resource` table here,
/// before anything is written. `DataType\Resource\AbstractResource::hydrate`
/// throws `NotFoundException` at the same point in upstream, and because that
/// runs during hydration the flush never happens.
pub async fn collect(
    api: &Api<'_>,
    payload: &Payload,
    control: &[&str],
) -> Result<Vec<ValueContent>, ApiError> {
    let sent = parse(api, payload, control, 0).await?;
    let valid = sent.into_iter().filter(|one| !one.gone_list);
    Ok(valid.map(|one| one.content).collect())
}

/// `collect` with what an update needs to find each value among the stored
/// ones. `depth` is the annotation nesting of the body.
pub(crate) async fn parse(
    api: &Api<'_>,
    payload: &Payload,
    control: &[&str],
    depth: u8,
) -> Result<Vec<Sent>, ApiError> {
    let mut sent = Vec::new();
    let mut errors = ValidationErrors::new();
    let mut lists = TermLists::default();
    for (key, value) in payload.members() {
        if is_control(api, key, control) {
            continue;
        }
        if !api.catalog().knows_term(key) {
            errors
                .entry(key.clone())
                .or_default()
                .push(messages::property_not_recognized(key));
            continue;
        }
        // A database may hold a vocabulary whose term is also a name of a read-only
        // member, and a read then answers that member with text.
        if READ_ONLY_MEMBERS.contains(&key.as_str()) && !value.is_array() {
            continue;
        }
        for object in body::record_entries(Some(value), key)? {
            let Some(one) = parse_one(api, &mut lists, key, object, depth).await? else {
                continue;
            };
            if let Some(id) = one.content.value_resource_id.filter(|_| !one.gone_list) {
                ensure_resource(api, id, &one.content.r#type).await?;
            }
            sent.push(one);
        }
    }
    if errors.is_empty() {
        Ok(sent)
    } else {
        Err(ApiError::Validation(errors))
    }
}

/// Whether a top-level member is control rather than a property term.
///
/// The `o:` namespace is the API's own: the hydrators read the members they
/// name and ignore every other `o:` member, and no vocabulary is registered
/// under the prefix `o`, so an `o:` member states no property value. The
/// read-only members are ignored by name. A member the catalog does know as a
/// term is never skipped either way.
fn is_control(api: &Api<'_>, key: &str, control: &[&str]) -> bool {
    control.contains(&key)
        || JSONLD_KEYWORDS.contains(&key)
        || ((key.starts_with("o:") || READ_ONLY_MEMBERS.contains(&key))
            && !api.catalog().knows_term(key))
}

/// `DataType\Resource\AbstractResource::hydrate`: the named value resource must
/// exist, and a missing one is the 404 `EntityManager::find` leaves to the
/// exception strategy. A kind the data type does not admit is the
/// `ValidationException` that method throws.
async fn ensure_resource(api: &Api<'_>, id: ResourceId, data_type: &str) -> Result<(), ApiError> {
    let Some(row) =
        with_db!(api.pool(), |db| ResourceRepo::new(db).get(id).await).map_err(db_error)?
    else {
        return Err(ApiError::not_found(messages::resource_not_found(id.0)));
    };
    if !admits(data_type, &row.resource_type) {
        let mut errors = ValidationErrors::new();
        errors.insert(
            "value".to_string(),
            vec![format!(
                "Invalid value resource {} for type {data_type}",
                row.resource_type
            )],
        );
        return Err(ApiError::Validation(errors));
    }
    Ok(())
}

/// `getValidValueResources` of each resource data type. A term list value hydrates through
/// `resource:item`. No type admits a value annotation: it belongs to the one value that holds it.
fn admits(data_type: &str, kind: &str) -> bool {
    match data_type {
        "resource" => [
            resource_type::ITEM,
            resource_type::ITEM_SET,
            resource_type::MEDIA,
        ]
        .contains(&kind),
        "resource:itemset" => kind == resource_type::ITEM_SET,
        "resource:media" => kind == resource_type::MEDIA,
        _ => kind == resource_type::ITEM,
    }
}

/// The term lists one request names, read once each.
#[derive(Default)]
struct TermLists {
    read: HashMap<u64, Option<TermList>>,
}

impl TermLists {
    /// The list a data type name names, `None` when the name is not a term list
    /// name or the list does not exist.
    async fn get(&mut self, api: &Api<'_>, data_type: &str) -> Result<Option<&TermList>, ApiError> {
        let Some(id) = term_list::list_id(data_type) else {
            return Ok(None);
        };
        if let std::collections::hash_map::Entry::Vacant(entry) = self.read.entry(id) {
            let list = with_db!(api.pool(), |db| CustomVocabRepo::new(db)
                .get(CustomVocabId(id))
                .await)
            .map_err(db_error)?
            .map(|row| {
                TermList::from_columns(
                    row.label,
                    row.lang,
                    row.item_set_id.map(|set| set.0),
                    row.terms.as_ref(),
                    row.uris.as_ref(),
                )
            });
            entry.insert(list);
        }
        Ok(self.read.get(&id).and_then(Option::as_ref))
    }
}

/// `DataType\CustomVocab::isValid` and `::hydrate` for one object: the first
/// of `value_resource_id`, `@id` and `@value` that is usable decides the
/// shape. `None` when none is, which `ValueHydrator` ignores.
fn term_value(
    list: &TermList,
    object: &serde_json::Map<String, Value>,
) -> Result<Option<(ValueKind, Option<String>)>, ApiError> {
    if let Some(raw) = object
        .get("value_resource_id")
        .filter(|raw| is_numeric(raw))
    {
        let Some(id) = ref_row(raw) else {
            return Err(ApiError::not_found(format!(
                "Resource not found with id {}.",
                crate::write::body::php_display(raw)
            )));
        };
        return Ok(Some((ValueKind::Resource(ResourceId(id)), None)));
    }
    if let Some(uri) = object
        .get("@id")
        .and_then(Value::as_str)
        .filter(|uri| !php_trim(uri).is_empty())
    {
        // `DataType\Uri::hydrate` reads `o:lang`; the list's language goes to
        // `@language`, which that hydrate does not read.
        let lang = object
            .get("o:lang")
            .and_then(Value::as_str)
            .map(str::to_string);
        let data = ValueKind::Uri {
            uri: uri.to_string(),
            label: list.uri_label(uri),
        };
        return Ok(Some((data, lang)));
    }
    if let Some(text) = object
        .get("@value")
        .and_then(Value::as_str)
        .filter(|text| !php_trim(text).is_empty())
    {
        return Ok(Some((
            ValueKind::Literal(text.to_string()),
            list.lang.clone(),
        )));
    }
    Ok(None)
}

/// The scalar half of one value object: its property, its data type name, its
/// object, its language and its visibility.
type Scalar = (PropertyId, String, ValueKind, Option<String>, bool);

/// The scalar half of one value object; `None` when the object names no usable
/// property, type or object (`ValueHydrator` ignores an invalid value). A
/// resource object whose `value_resource_id` is numeric but names no row is the
/// 404 `DataType\Resource\AbstractResource::hydrate` throws.
fn parse_scalar(
    api: &Api<'_>,
    term: &str,
    object: &serde_json::Map<String, Value>,
    list: Option<&TermList>,
) -> Result<Option<Scalar>, ApiError> {
    let property = match object.get("property_id") {
        Some(Value::String(name)) if name == "auto" => {
            let Some(property) = api.catalog().property_id(term) else {
                return Ok(None);
            };
            property
        }
        Some(Value::Number(number)) => {
            let Some(id) = number.as_u64() else {
                return Ok(None);
            };
            PropertyId(id)
        }
        _ => return Ok(None),
    };
    let is_public = object
        .get("is_public")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let type_name = object.get("type").and_then(Value::as_str).unwrap_or("");
    if let Some(list) = list {
        return Ok(term_value(list, object)?
            .map(|(data, lang)| (property, type_name.to_string(), data, lang, is_public)));
    }
    let data = match type_name {
        "uri" => {
            let Some(uri) = object.get("@id").and_then(Value::as_str) else {
                return Ok(None);
            };
            if !uri_is_valid(uri) {
                return Ok(None);
            }
            let label = object
                .get("o:label")
                .and_then(Value::as_str)
                .map(str::to_string);
            ValueKind::Uri {
                uri: uri.to_string(),
                label,
            }
        }
        kind if kind.starts_with("resource") => {
            // `AbstractResource::isValid` requires `is_numeric`, so a value
            // that is not numeric is ignored rather than looked up.
            let Some(raw) = object.get("value_resource_id") else {
                return Ok(None);
            };
            if !is_numeric(raw) {
                return Ok(None);
            }
            let Some(id) = ref_row(raw) else {
                return Err(ApiError::not_found(messages::resource_not_found(
                    crate::write::body::php_display(raw),
                )));
            };
            ValueKind::Resource(ResourceId(id))
        }
        // A type nobody registers takes the shape of its members, as its read does.
        kind if kind != "literal"
            && !object.contains_key("@value")
            && object.get("value_resource_id").is_some_and(is_numeric) =>
        {
            let Some(id) = object.get("value_resource_id").and_then(ref_row) else {
                return Ok(None);
            };
            ValueKind::Resource(ResourceId(id))
        }
        kind if kind != "literal"
            && !object.contains_key("@value")
            && object.contains_key("@id") =>
        {
            let uri = object.get("@id").and_then(Value::as_str);
            let Some(uri) = uri.filter(|uri| uri_is_valid(uri)) else {
                return Ok(None);
            };
            ValueKind::Uri {
                uri: uri.to_string(),
                label: object
                    .get("o:label")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            }
        }
        _ => {
            let Some(text) = object.get("@value").and_then(Value::as_str) else {
                return Ok(None);
            };
            if !literal_is_valid(text) {
                return Ok(None);
            }
            ValueKind::Literal(text.to_string())
        }
    };
    // `Uri::hydrate` reads `o:lang`, the member its `getJsonLd` writes;
    // `Literal::hydrate` reads `@language`.
    let lang_key = match data {
        ValueKind::Uri { .. } => "o:lang",
        _ => "@language",
    };
    let lang = object
        .get(lang_key)
        .and_then(Value::as_str)
        .map(str::to_string);
    // `ValueHydrator` stores `$dataType->getName()`: a resource value keeps the
    // core name it was sent with. A name the port does not register is stored
    // under its shape, the port's fallback for module types it does not know.
    let stored = match &data {
        ValueKind::Literal(_) => "literal",
        ValueKind::Uri { .. } => "uri",
        ValueKind::Resource(_) => match type_name {
            "resource:item" | "resource:itemset" | "resource:media" => type_name,
            _ => "resource",
        },
    };
    Ok(Some((property, stored.to_string(), data, lang, is_public)))
}

async fn parse_one(
    api: &Api<'_>,
    lists: &mut TermLists,
    term: &str,
    object: &serde_json::Map<String, Value>,
    depth: u8,
) -> Result<Option<Sent>, ApiError> {
    let type_name = object.get("type").and_then(Value::as_str).unwrap_or("");
    let list = lists.get(api, type_name).await?;
    let listed = list.is_some();
    let Some(scalar) = parse_scalar(api, term, object, list)? else {
        return Ok(None);
    };
    let note = match object.get("@annotation") {
        Some(Value::Object(map)) if !map.is_empty() && depth < MAX_ANNOTATION_DEPTH => {
            let payload = Payload::from_object(map.clone());
            let values = Box::pin(parse(api, &payload, ANNOTATION_CONTROL, depth + 1)).await?;
            Some(SentNote { payload, values })
        }
        _ => None,
    };
    let gone_list = !listed && term_list::list_id(type_name).is_some();
    let mut content = content(scalar);
    if gone_list {
        // The name decides how the content is compared with a stored value of that list.
        content.r#type = type_name.to_string();
    }
    Ok(Some(Sent {
        content,
        type_name: type_name.to_string(),
        listed,
        gone_list,
        note,
    }))
}

/// Delete every value on a resource, and each value's annotation resource.
pub async fn clear(api: &Api<'_>, resource: ResourceId) -> Result<(), ApiError> {
    with_db!(api.pool(), |db| ValueRepo::new(db)
        .replace_all(resource, &[])
        .await)
    .map_err(db_error)
}

/// The columns a parsed value stores.
fn content((property_id, data_type, data, lang, is_public): Scalar) -> ValueContent {
    let (value, uri, value_resource_id) = match data {
        ValueKind::Literal(text) => (Some(text), None, None),
        ValueKind::Uri { uri, label } => (label, Some(uri), None),
        ValueKind::Resource(id) => (None, None, Some(id)),
    };
    ValueContent {
        property_id,
        value_resource_id,
        value_annotation_id: None,
        r#type: data_type,
        lang,
        value,
        uri,
        is_public,
    }
}

/// `ResourceTitleHydrator`: the first non-empty value of the template's title
/// property, or of `dcterms:title` when there is no template.
pub async fn title_for(
    api: &Api<'_>,
    template: Option<TemplateId>,
    values: &[ValueTree],
) -> Result<Option<String>, ApiError> {
    let title_property = match template {
        Some(id) => with_db!(api.pool(), |db| TemplateRepo::new(db).get(id).await)
            .map_err(db_error)?
            .and_then(|row| row.title_property_id),
        None => None,
    };
    let title_property = match title_property {
        Some(property) => Some(property),
        None => api.catalog().property_id("dcterms:title"),
    };
    let Some(title_property) = title_property else {
        return Ok(None);
    };
    // A link names no title: its row holds no text.
    let text = values
        .iter()
        .map(|value| &value.content)
        .filter(|content| {
            content.property_id == title_property && content.value_resource_id.is_none()
        })
        .find_map(|content| content.value.clone().filter(|text| !text.is_empty()));
    Ok(text)
}
