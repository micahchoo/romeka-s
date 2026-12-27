//! Shared hydration for the resource entities (items, item sets, media).
//!
//! `AbstractResourceEntityAdapter::hydrate` sets `o:is_public`, the values,
//! the owner, the resource class and template, the title (through
//! `ResourceTitleHydrator`) and the thumbnail, then stamps the timestamps. On a
//! full update `shouldHydrate` is true for every member, so an absent
//! `o:resource_class` clears the class and an absent `o:is_public` resets it to
//! the default `true`. `o:owner` is the exception: it changes only when the
//! member names an id, and an explicit `{"o:id": null}` clears it.
//!
//! A referenced id that does not exist is a 404, because upstream `findEntity`
//! throws `NotFoundException` before the row is written.

use omeka_core::ids::UserId as CoreUserId;
use omeka_core::permissions::{Action, Context, SubjectKind};
use omeka_db::DbError;
use omeka_db::ids::{AssetId, ClassId, PropertyId, TemplateId, UserId};
use omeka_db::repos::{
    AssetRepo, ClassRepo, ImportTouchRepo, PropertyRepo, Seen, TemplateRepo, UserRepo,
};
use omeka_db::rows::{Counted, ImageValue, ImportTarget, NewResource, ResourceRow, ValueTree};
use omeka_db::with_db;
use serde_json::Value;

use crate::errors::{ApiError, ValidationErrors};
use crate::read::{Api, db_error};
use crate::revision;
use crate::write::body::{Payload, ref_row};
use crate::write::stored::{self, Merged, Stored};
use crate::write::values::{self, Sent};

/// The shared resource half of one create or update.
#[derive(Debug, Clone, PartialEq)]
pub struct Hydrated {
    pub resource: NewResource,
    pub values: Vec<ValueTree>,
    /// `ValueHydrator` line 162: a partial update whose body named no valid
    /// value leaves every stored value alone. A create, a full update, and a
    /// partial update that named one all replace the stored set.
    pub keep_stored_values: bool,
    /// The stored values this was decided from, when it read them.
    pub read: Option<Vec<ImageValue>>,
}

/// Decide an update or a delete and write it, again when another write changed the record in between: `once`
/// answers `None` then, and has written nothing.
///
/// Each run after the first follows a save of somebody else, so the last one is reached only on a
/// record that many people save without a break.
pub(crate) async fn decide_and_save<F, T>(once: impl Fn() -> F) -> Result<T, ApiError>
where
    F: Future<Output = Result<Option<T>, ApiError>>,
{
    const RUNS: usize = 30;
    for _ in 0..RUNS {
        if let Some(answer) = once().await? {
            return Ok(answer);
        }
    }
    Err(ApiError::Conflict {
        message: crate::messages::RECORD_KEEPS_CHANGING.to_string(),
    })
}

/// The record as it is now, for a delete that goes on only while it still is that one.
pub(crate) async fn seen(api: &Api<'_>, target: ImportTarget) -> Result<Seen, ApiError> {
    with_db!(api.pool(), |db| ImportTouchRepo::new(db).seen(target).await).map_err(db_error)
}

/// What a save answered, with `None` for a record that changed after this request read it. One that
/// changed after its person read it is the 409 of [`crate::revision`].
pub(crate) async fn unless_changed<T>(
    api: &Api<'_>,
    record: Counted,
    saved: Result<T, DbError>,
) -> Result<Option<T>, ApiError> {
    match saved {
        Err(error) if error.is_conflict() => Ok(None),
        Err(error) if error.is_stale() => Err(revision::stale(api, record).await),
        saved => saved.map(Some).map_err(db_error),
    }
}

/// The entity one hydration writes: its ACL kind, and the owner it holds
/// before the body is read when no stored row says otherwise. That is none,
/// except for a new media, which holds its item's owner.
#[derive(Debug, Clone, Copy)]
pub struct Owned {
    pub kind: SubjectKind,
    pub before: Option<UserId>,
}

impl Owned {
    /// An entity that holds no owner before its body is read.
    pub const fn new(kind: SubjectKind) -> Self {
        Self { kind, before: None }
    }
}

/// Hydrate the shared resource columns.
///
/// `partial` mirrors `Request::getOption('isPartial')`: a `PATCH` keeps a
/// member the body omits; a `PUT` resets it.
pub async fn hydrate(
    api: &Api<'_>,
    payload: &Payload,
    control: &[&str],
    owned: Owned,
    existing: Option<&ResourceRow>,
    partial: bool,
) -> Result<Hydrated, ApiError> {
    let sent = values::parse(api, payload, control, 0).await?;
    let stored = match existing {
        // Nothing to compare: such a write keeps every value.
        Some(row) if partial && sent.is_empty() => Some(Stored::unread(row)),
        Some(row) => Some(Stored::load(api, row).await?),
        None => None,
    };
    let read = stored
        .as_ref()
        .filter(|_| !(partial && sent.is_empty()))
        .map(Stored::images);
    let hydrated = hydrate_over(api, payload, owned, stored, sent, partial, 0).await?;
    Ok(Hydrated { read, ..hydrated })
}

/// `hydrate` for the values `sent` of the body over what is `stored`. `depth`
/// is the annotation nesting: a resource is at 0, its values' notes at 1. A
/// note is always `partial`, because no read gives its owner, class, template,
/// thumbnail or visibility.
pub(crate) async fn hydrate_over(
    api: &Api<'_>,
    payload: &Payload,
    owned: Owned,
    stored: Option<Stored>,
    sent: Vec<Sent>,
    partial: bool,
    depth: u8,
) -> Result<Hydrated, ApiError> {
    let is_note = depth > 0;
    let any_shown = stored.as_ref().is_some_and(Stored::any_shown);
    let (existing, before) = match stored {
        Some(stored) => (Some(stored.row), stored.values),
        None => (None, Vec::new()),
    };
    let existing = existing.as_ref();
    let Merged { stated, values } = stored::merge(api, before, sent, depth).await?;
    let keep_stored_values = partial && !is_note && stated.is_empty();

    let is_public = match (partial, payload.get("o:is_public")) {
        (true, None) => existing.map(|row| row.is_public).unwrap_or(true),
        _ => payload.bool_member("o:is_public", true),
    };
    let owner_id = match (partial && !payload.has("o:owner"), existing) {
        (true, Some(row)) => row.owner_id,
        // A note with no value in the caller's read follows the owner rule of a new one.
        (_, Some(row)) if is_note && !any_shown => {
            let named = named_owner(api, payload, owned.kind, None).await?;
            named.or(row.owner_id)
        }
        _ => {
            owner_member(
                api,
                payload,
                owned.kind,
                existing.is_none(),
                existing.map_or(owned.before, |row| row.owner_id),
            )
            .await?
        }
    };
    let resource_class_id = match (partial && !payload.has("o:resource_class"), existing) {
        (true, Some(row)) => row.resource_class_id,
        _ => class(api, payload).await?,
    };
    let resource_template_id = match (partial && !payload.has("o:resource_template"), existing) {
        (true, Some(row)) => row.resource_template_id,
        _ => template(api, payload).await?,
    };
    let thumbnail_id = match (partial && !payload.has("o:thumbnail"), existing) {
        (true, Some(row)) => row.thumbnail_id,
        _ => asset(api, payload).await?,
    };
    let title = match (keep_stored_values, existing) {
        (true, Some(row)) if row.resource_template_id == resource_template_id => row.title.clone(),
        // Another item type can title by another property.
        (true, Some(row)) => {
            let stored = Stored::load(api, row).await?.into_values();
            values::title_for(api, resource_template_id, &stored).await?
        }
        _ => values::title_for(api, resource_template_id, &values).await?,
    };
    let checked = !is_note || payload.has("o:resource_template");
    if let Some(template) = resource_template_id.filter(|_| checked) {
        // The check counts the values the caller reads.
        let present = match (keep_stored_values, existing) {
            (true, Some(row)) => Stored::load(api, row).await?.shown_properties(),
            _ => stated,
        };
        require_template_values(api, template, &present).await?;
    }

    Ok(Hydrated {
        resource: NewResource {
            owner_id,
            resource_class_id,
            resource_template_id,
            thumbnail_id,
            title,
            is_public,
            created: existing.map(|row| row.created),
        },
        values,
        keep_stored_values,
        read: None,
    })
}

/// `AbstractResourceEntityAdapter::validateEntity`: every required property of
/// the template needs a value with the same property id, and each one missing
/// is a message under `o:resource_template_property`.
async fn require_template_values(
    api: &Api<'_>,
    template: TemplateId,
    present: &[PropertyId],
) -> Result<(), ApiError> {
    let Some(row) =
        with_db!(api.pool(), |db| TemplateRepo::new(db).get(template).await).map_err(db_error)?
    else {
        return Ok(());
    };
    let mut messages = Vec::new();
    for prop in with_db!(api.pool(), |db| TemplateRepo::new(db)
        .list_properties(template)
        .await)
    .map_err(db_error)?
    {
        if !prop.is_required || present.contains(&prop.property_id) {
            continue;
        }
        let label = match prop.alternate_label.filter(|label| !label.is_empty()) {
            Some(label) => label,
            None => with_db!(api.pool(), |db| PropertyRepo::new(db)
                .get(prop.property_id)
                .await)
            .map_err(db_error)?
            .map(|property| property.label)
            .unwrap_or_default(),
        };
        messages.push(crate::messages::template_requires_value(&row.label, label));
    }
    if messages.is_empty() {
        return Ok(());
    }
    let mut errors = ValidationErrors::new();
    errors.insert("o:resource_template_property".to_string(), messages);
    Err(ApiError::Validation(errors))
}

/// Copy the writable resource columns of `new` onto a stored row, leaving the
/// id, `created` and `resource_type` alone, as `update_resource_columns` does.
pub fn apply(row: &mut ResourceRow, new: &NewResource) {
    row.owner_id = new.owner_id;
    row.resource_class_id = new.resource_class_id;
    row.resource_template_id = new.resource_template_id;
    row.thumbnail_id = new.thumbnail_id;
    row.title = new.title.clone();
    row.is_public = new.is_public;
}

/// `AbstractEntityAdapter::hydrateOwner` for an entity that carries an owner.
///
/// `before` is the owner the entity holds when hydration starts: the stored one
/// on an update, none on a create, except that a new media already holds its
/// item's owner (`MediaAdapter::hydrateOwner`).
///
/// A member that names no `o:id` at all, `{"o:owner":{}}` among them, says
/// nothing about the owner. An `o:id` that is present but not numeric, an
/// explicit null included, reads as a null id. A numeric id is cast with
/// `(int)`. Upstream acts only when that id differs from `before`, and then
/// first authorizes `change-owner`, which only the admin roles hold, so a
/// refused caller who names a missing user is told 403, not 404. A zero id then
/// clears the owner, and anything else must exist (`findEntity` throws). A
/// create left with no owner belongs to the caller.
pub(crate) async fn owner_member(
    api: &Api<'_>,
    payload: &Payload,
    kind: SubjectKind,
    create: bool,
    before: Option<UserId>,
) -> Result<Option<UserId>, ApiError> {
    let owner = named_owner(api, payload, kind, before).await?;
    Ok(if create {
        owner.or(api.actor().user())
    } else {
        owner
    })
}

async fn named_owner(
    api: &Api<'_>,
    payload: &Payload,
    kind: SubjectKind,
    before: Option<UserId>,
) -> Result<Option<UserId>, ApiError> {
    // `array_key_exists('o:id', $data['o:owner'])`, not `isset`: an explicit
    // null enters the branch upstream.
    let names_id = payload
        .get("o:owner")
        .and_then(Value::as_object)
        .is_some_and(|owner| owner.contains_key("o:id"));
    if !names_id {
        return Ok(before);
    }
    let named = payload
        .numeric_ref("o:owner")
        .map(|raw| crate::write::body::cast_int(raw).unwrap_or(0));
    if named == before.and_then(|owner| i64::try_from(owner.0).ok()) {
        return Ok(before);
    }
    let entity = Context::owned(kind, before.map(|owner| CoreUserId::new(owner.0)));
    if !api.actor().is_allowed(Action::ChangeOwner, &entity) {
        return Err(ApiError::PermissionDenied {
            message: crate::messages::permission_denied("change-owner", kind.class_name()),
        });
    }
    let integer = match named {
        None | Some(0) => return Ok(None),
        Some(integer) => integer,
    };
    let Ok(id) = u64::try_from(integer) else {
        // `findEntity((int) $id)`: the criteria is the cast integer, not the
        // string the body carried.
        return Err(not_found(USER_CLASS, &Value::from(integer)));
    };
    let id = UserId(id);
    if with_db!(api.pool(), |db| UserRepo::new(db).get(id).await)
        .map_err(db_error)?
        .is_none()
    {
        return Err(not_found(USER_CLASS, &Value::from(integer)));
    }
    Ok(Some(id))
}

const USER_CLASS: &str = "Omeka\\Entity\\User";

async fn class(api: &Api<'_>, payload: &Payload) -> Result<Option<ClassId>, ApiError> {
    let Some(raw) = payload.numeric_ref("o:resource_class") else {
        return Ok(None);
    };
    let Some(id) = ref_row(raw) else {
        return Err(not_found(CLASS_CLASS, raw));
    };
    let id = ClassId(id);
    if with_db!(api.pool(), |db| ClassRepo::new(db).get(id).await)
        .map_err(db_error)?
        .is_none()
    {
        return Err(not_found(CLASS_CLASS, raw));
    }
    Ok(Some(id))
}

const CLASS_CLASS: &str = "Omeka\\Entity\\ResourceClass";

async fn template(api: &Api<'_>, payload: &Payload) -> Result<Option<TemplateId>, ApiError> {
    let Some(raw) = payload.numeric_ref("o:resource_template") else {
        return Ok(None);
    };
    let Some(id) = ref_row(raw) else {
        return Err(not_found(TEMPLATE_CLASS, raw));
    };
    let id = TemplateId(id);
    if with_db!(api.pool(), |db| TemplateRepo::new(db).get(id).await)
        .map_err(db_error)?
        .is_none()
    {
        return Err(not_found(TEMPLATE_CLASS, raw));
    }
    Ok(Some(id))
}

const TEMPLATE_CLASS: &str = "Omeka\\Entity\\ResourceTemplate";

/// `AbstractEntityAdapter::hydrateThumbnail` for `o:thumbnail`: a numeric id
/// that names no asset is the 404 `findEntity` throws, and a member that names
/// no usable id clears the thumbnail.
pub(crate) async fn asset(api: &Api<'_>, payload: &Payload) -> Result<Option<AssetId>, ApiError> {
    let Some(raw) = payload.numeric_ref("o:thumbnail") else {
        return Ok(None);
    };
    let Some(id) = ref_row(raw) else {
        return Err(not_found(ASSET_CLASS, raw));
    };
    let id = AssetId(id);
    if with_db!(api.pool(), |db| AssetRepo::new(db).get(id).await)
        .map_err(db_error)?
        .is_none()
    {
        return Err(not_found(ASSET_CLASS, raw));
    }
    Ok(Some(id))
}

const ASSET_CLASS: &str = "Omeka\\Entity\\Asset";

/// `AbstractEntityAdapter::findEntity` for a body-supplied reference: the
/// criteria is the value the body carried, printed as `json_encode` prints it.
pub fn not_found(class: &str, raw: &Value) -> ApiError {
    ApiError::not_found(crate::messages::entity_not_found(
        class,
        crate::write::body::ref_criteria(raw),
    ))
}
