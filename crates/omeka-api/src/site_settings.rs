//! The site settings a site stores in `site_setting`, one row per key.
//!
//! Upstream saves every field of `View/Form/SiteSettingsForm` as its own
//! `site_setting` row (`Controller/SiteAdmin/IndexController.php:127-130`),
//! keyed by `(id, site_id)` with the value JSON-encoded
//! (`AbstractTargetSettings::set`). A theme's own settings are a separate row,
//! under `theme_settings_<theme>` ([`crate::theme_settings`]).
//!
//! Upstream has no API member for site settings because its admin is
//! server-rendered. The port is API-first, so the map travels as
//! `o:site_settings` on the site document and the site write accepts it. This
//! module is the boundary: it lists the rows as one map and writes a map back
//! as rows, never touching the theme's own row.

use omeka_db::DbPool;
use omeka_db::ids::SiteId;
use omeka_db::repos::SiteSettingRepo;
use omeka_db::with_db;
use serde_json::{Map, Value};

use crate::errors::{ApiError, ValidationErrors};
use crate::messages;
use crate::read::db_error;
use crate::theme_settings;

/// The stored site settings as one map, `None` when the site stores none.
/// Theme-owned rows (`theme_settings_<theme>`) are not site settings and stay
/// out of the map.
///
/// # Errors
/// [`ApiError::Internal`] when the rows cannot be read.
pub async fn load(pool: &DbPool, site: SiteId) -> Result<Option<Value>, ApiError> {
    let rows = with_db!(pool, |db| SiteSettingRepo::new(db).list(site).await).map_err(db_error)?;
    let mut map = Map::new();
    for row in rows {
        if theme_settings::owns(&row.id) {
            continue;
        }
        map.insert(row.id, row.value);
    }
    if map.is_empty() {
        Ok(None)
    } else {
        Ok(Some(Value::Object(map)))
    }
}

/// What an `o:site_settings` member changes: each key with its new value, or `None` to remove it.
///
/// `null` removes every site setting this site stores; an object writes each key and removes a key
/// whose value is `null`; a key the object omits keeps what it holds, so a `PATCH` from one admin
/// form does not clear the settings another form owns. A member that is neither an object nor `null`
/// is a validation error, keyed by `o:site_settings`.
///
/// # Errors
/// [`ApiError::Validation`] for a non-object member, [`ApiError::Internal`] when the stored rows
/// cannot be read.
pub async fn changes(
    pool: &DbPool,
    site: SiteId,
    value: &Value,
) -> Result<Vec<(String, Option<Value>)>, ApiError> {
    // A theme's map stays the theme's: the caller writes it through `o:theme_settings`, not here.
    match value {
        Value::Null => {
            let rows =
                with_db!(pool, |db| SiteSettingRepo::new(db).list(site).await).map_err(db_error)?;
            let keys = rows.into_iter().map(|row| row.id);
            Ok(keys
                .filter(|key| !theme_settings::owns(key))
                .map(|key| (key, None))
                .collect())
        }
        Value::Object(map) => Ok(map
            .iter()
            .filter(|(key, _)| !theme_settings::owns(key))
            .map(|(key, new)| (key.clone(), (!new.is_null()).then(|| new.clone())))
            .collect()),
        other => Err(not_object(other)),
    }
}

/// The rows a site created with this `o:site_settings` member starts with.
///
/// [`changes`] of a site that has no rows yet: a `null` member or
/// key writes nothing, and a theme-owned key stays the theme's.
///
/// # Errors
/// [`ApiError::Validation`] for a member that is neither an object nor `null`.
pub fn new_site_rows(value: Option<&Value>) -> Result<Vec<(String, Value)>, ApiError> {
    match value {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Object(map)) => Ok(map
            .iter()
            .filter(|(key, stored)| !theme_settings::owns(key) && !stored.is_null())
            .map(|(key, stored)| (key.clone(), stored.clone()))
            .collect()),
        Some(other) => Err(not_object(other)),
    }
}

fn not_object(value: &Value) -> ApiError {
    let mut errors = ValidationErrors::new();
    errors.insert(
        "o:site_settings".to_string(),
        vec![messages::site_settings_not_object(json_kind(value))],
    );
    ApiError::Validation(errors)
}

/// The JSON type name a value carries, for the error message.
fn json_kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_kind_names_each_shape() {
        assert_eq!(json_kind(&Value::Array(Vec::new())), "an array");
        assert_eq!(json_kind(&Value::String("x".into())), "a string");
    }
}
