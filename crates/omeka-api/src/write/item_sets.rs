//! `POST` and `PUT` for `item_sets`.
//!
//! `ItemSetAdapter::hydrate` adds `o:is_open` to the shared resource hydration.
//! `isOpen` defaults to false, and a full `PUT` that omits `o:is_open` resets it
//! to false.

use omeka_core::permissions::SubjectKind;
use omeka_db::ids::ItemSetId;
use omeka_db::repos::ItemSetRepo;
use omeka_db::rows::{AsRead, Counted, ItemSetRow, NewItemSet, RequestKey};
use omeka_db::with_db;

use crate::errors::ApiError;
use crate::read::{Api, ApiResponse, db_error, not_found, parse_id};
use crate::revision;
use crate::write::access;
use crate::write::body::Payload;
use crate::write::fulltext;
use crate::write::resource;
use crate::write::values;

const ITEM_SET_CLASS: &str = "Omeka\\Entity\\ItemSet";
const OWNED: resource::Owned = resource::Owned::new(SubjectKind::ItemSet);

const CONTROL: &[&str] = &[
    "o:is_public",
    "o:owner",
    "o:resource_class",
    "o:resource_template",
    "o:thumbnail",
    "o:is_open",
];

pub async fn create(
    api: &Api<'_>,
    payload: &Payload,
    key: Option<&RequestKey>,
) -> Result<ApiResponse, ApiError> {
    let hydrated = resource::hydrate(api, payload, CONTROL, OWNED, None, false).await?;
    let row = with_db!(api.pool(), |db| ItemSetRepo::new(db)
        .create_whole(
            &NewItemSet {
                resource: hydrated.resource,
                is_open: payload.bool_member("o:is_open", false),
            },
            &hydrated.values,
            key,
        )
        .await)
    .map_err(db_error)?;
    api.read_member("item_sets", &row.resource.id.0.to_string())
        .await
}

pub async fn update(
    api: &Api<'_>,
    raw_id: &str,
    payload: &Payload,
    partial: bool,
) -> Result<ApiResponse, ApiError> {
    resource::decide_and_save(|| update_once(api, raw_id, payload, partial)).await
}

async fn update_once(
    api: &Api<'_>,
    raw_id: &str,
    payload: &Payload,
    partial: bool,
) -> Result<Option<ApiResponse>, ApiError> {
    let id = parse_id(ITEM_SET_CLASS, raw_id)?;
    let Some(mut row) = with_db!(api.pool(), |db| ItemSetRepo::new(db)
        .get(ItemSetId(id))
        .await)
    .map_err(db_error)?
    else {
        return Err(not_found(ITEM_SET_CLASS, raw_id));
    };
    api.authorize_resource(ITEM_SET_CLASS, row.resource.owner_id)?;
    let hydrated =
        resource::hydrate(api, payload, CONTROL, OWNED, Some(&row.resource), partial).await?;
    let read = AsRead {
        row: row.clone(),
        values: hydrated.read,
    };
    resource::apply(&mut row.resource, &hydrated.resource);
    if !partial || payload.has("o:is_open") {
        row.is_open = payload.bool_member("o:is_open", false);
    }
    let values = (!hydrated.keep_stored_values).then_some(hydrated.values.as_slice());
    let saver = revision::saver(api, payload)?;
    let saved = with_db!(api.pool(), |db| ItemSetRepo::new(db)
        .save(&read, &row, values, saver)
        .await);
    let record = Counted::Resource(row.resource.id);
    let Some(found) = resource::unless_changed(api, record, saved).await? else {
        return Ok(None);
    };
    if !found {
        return Err(not_found(ITEM_SET_CLASS, raw_id));
    }
    api.read_saved("item_sets", raw_id, revision::number_after(&saver))
        .await
        .map(Some)
}

/// Delete an item set. `item_item_set` and `site_item_set` go with the database
/// cascade, which is Doctrine's rule here too (`Entity/ItemSet.php` maps the
/// memberships, it does not cascade remove to them); the values go first, as
/// `Entity/Resource.php:85` cascades remove to them.
pub async fn delete(api: &Api<'_>, raw_id: &str) -> Result<ApiResponse, ApiError> {
    let row = deletable(api, raw_id).await?;
    let answer = crate::read::item_set_document(api, &row, None).await?;
    values::clear(api, row.resource.id).await?;
    let stamp = super::items::edit_stamp(api);
    with_db!(api.pool(), |db| ItemSetRepo::new(db)
        .delete(row.id(), &stamp)
        .await)
    .map_err(db_error)?;
    fulltext::remove(api, "item_sets", row.resource.id).await?;
    Ok(answer)
}

/// The item set a delete names, once the actor may delete it.
pub(crate) async fn deletable(api: &Api<'_>, raw_id: &str) -> Result<ItemSetRow, ApiError> {
    let id = parse_id(ITEM_SET_CLASS, raw_id)?;
    let Some(row) = with_db!(api.pool(), |db| ItemSetRepo::new(db)
        .get(ItemSetId(id))
        .await)
    .map_err(db_error)?
    else {
        return Err(not_found(ITEM_SET_CLASS, raw_id));
    };
    access::resource_entity(api.actor(), ITEM_SET_CLASS, row.resource.owner_id)?;
    Ok(row)
}
