//! The user and global settings the API exposes, and the admin locale they
//! resolve to.
//!
//! Upstream's admin is server-rendered, so its user settings and its global
//! settings never cross the API: `Admin\UserController::editAction` writes the
//! `user-settings` fieldset straight into `user_setting`, and
//! `Admin\SettingController::browseAction` writes `SettingForm` into `setting`.
//! The port's admin is an SPA, so both travel over HTTP, and this module is the
//! boundary. Only the keys in [`USER_SETTINGS`] and [`GLOBAL_SETTINGS`] cross
//! it: a caller cannot reach a row the port's admin has no field for.
//!
//! Three user keys are port-only, so upstream ignores their rows: the admin's
//! lessons record which lessons a user has seen ([`LESSONS_SEEN`]) and whether
//! the user switched lessons off ([`HIDE_LESSONS`]), and the Items screen's
//! saved lists are named browse queries ([`SAVED_LISTS`]). Only the user
//! themselves reads the saved lists ([`load_user`]).
//!
//! A user's settings travel as `o:user_settings` on the user document and the
//! user write, the way `o:site_settings` travels on the site
//! ([`crate::site_settings`]). The global settings have their own port-only
//! route, which only a global admin may read or write.
//!
//! Three global keys are upstream's file validation settings, which
//! `Omeka\File\Validator` reads ([`file_validation`]). A list with no row
//! means upstream's default list, because a Romeka install never ran
//! upstream's `AddDefaultSettingsTask`, which stores the defaults. So
//! [`read_global`] answers each of the three as it applies, and a `null` write
//! restores the default.
//!
//! Five global keys are port-only: [`IMPORT_ALLOW_PRIVATE_URLS`] lets every
//! fetch an ingester makes reach private addresses ([`address_policy`]), and
//! four counts bound an import's uploads and how long its files stay
//! ([`upload_settings`]). Each count answers its default when no row holds
//! it, and a `null` write restores the default. A sixth, [`ANNOTATIONS_PUBLIC`],
//! is the annotation off switch: absent or `true` means on. A seventh,
//! [`TRASH_DAYS`], is how many days a bulk delete's trash keeps its items
//! ([`trash_days`]), a count like the upload ones.
//!
//! Seven global keys are `SettingForm`'s general, display, editing and search
//! fields. Four of them shape screens every caller sees, so [`installation`]
//! answers those to anyone: the title, the page size, the time zone and
//! whether a new item set starts private. One, [`INDEX_FULLTEXT_SEARCH`], is a
//! request, not a setting: `true` asks for the index job, and upstream's
//! `SettingController` never stores it.
//!
//! The admin locale is `MvcListeners::bootstrapLocale` (lines 132-146): the
//! signed-in user's `locale`, else the global `locale`, else none, which the
//! client reads as its own default.

use omeka_db::DbError;
use omeka_db::DbPool;
use omeka_db::ids::{JobId, PropertyId, UserId};
use omeka_db::repos::{JobRepo, MediaVisibility, SettingRepo, UserSettingRepo, ValueRepo};
use omeka_db::rows::{MediaRow, NewJob, ValueRow};
use omeka_db::with_db;
use omeka_media::http_guard::AddressPolicy;
use omeka_media::validation::{DEFAULT_EXTENSIONS, DEFAULT_MEDIA_TYPES, FileValidation};
use serde_json::{Map, Value};

use crate::auth::Actor;
use crate::errors::{ApiError, ValidationErrors};
use crate::messages;
use crate::read::catalog::Catalog;
use crate::read::response::serialize;
use crate::read::{Api, ApiResponse, db_error};
use crate::time_zones::TIME_ZONES;
use crate::write::users::email_is_valid;

/// The `locale` key, in `setting` and in `user_setting` alike.
pub const LOCALE: &str = "locale";

/// The ids of the admin lessons a user has seen, a list of strings.
pub const LESSONS_SEEN: &str = "romeka_lessons_seen";

/// `true` when the user switched the admin lessons off.
pub const HIDE_LESSONS: &str = "romeka_hide_lessons";

/// The Items lists a user saved: `[{"name": ..., "query": ...}]`, where `query`
/// is the Items screen's own URL query. The admin reads the query; the server
/// stores it as text.
pub const SAVED_LISTS: &str = "romeka_saved_lists";

/// The most saved lists one user keeps.
pub const MOST_SAVED_LISTS: usize = 100;

/// The longest saved list name, in characters.
const LONGEST_LIST_NAME: usize = 200;

/// The longest saved list query, in bytes.
const LONGEST_LIST_QUERY: usize = 4000;

/// `SettingForm`'s allowed media types, a list of strings.
pub const MEDIA_TYPE_WHITELIST: &str = "media_type_whitelist";

/// `SettingForm`'s allowed file extensions, a list of strings.
pub const EXTENSION_WHITELIST: &str = "extension_whitelist";

/// `SettingForm`'s switch that turns file validation off.
pub const DISABLE_FILE_VALIDATION: &str = "disable_file_validation";

/// `SettingForm`'s property term (`media_alt_text_property`) whose value
/// describes a media that stores no alt text.
pub const MEDIA_ALT_TEXT_PROPERTY: &str = "media_alt_text_property";

/// The operator's switch that lifts the URL guard's address check, so an
/// ingester may fetch from loopback, link-local and private ranges
/// (docs/import-v2.md "URL sources"). Port-only; upstream fetches any URL.
pub const IMPORT_ALLOW_PRIVATE_URLS: &str = "import_allow_private_urls";

/// The largest file one upload, one extracted ZIP entry or one URL fetch
/// may be, in bytes (docs/import-v2.md "Staging", "URL sources").
pub const IMPORT_UPLOAD_MAX_FILE: &str = "import_upload_max_file";

/// The most bytes one import's uploads may hold, counting the uploads still
/// in progress.
pub const IMPORT_UPLOAD_MAX_TOTAL: &str = "import_upload_max_total";

/// Days an import's uploaded files stay after it is done or undone, or after
/// its last run attempt failed.
pub const IMPORT_STAGING_KEEP_DAYS: &str = "import_staging_keep_days";

/// Days a draft's uploaded files stay after the draft was last worked on.
pub const IMPORT_DRAFT_STAGING_KEEP_DAYS: &str = "import_draft_staging_keep_days";

/// Whether visitors who may not update a media see its notes. Absent or `true`
/// means on, so a site that never saved the setting shows its notes. A stored
/// `false` hides notes but keeps captions, on every projection (the WAP
/// container, the manifest, the public page and search).
pub const ANNOTATIONS_PUBLIC: &str = "romeka_annotations_public";

/// `SettingForm`'s installation title, required. The admin header, the admin
/// page title, the public site and mail name the installation by it.
pub const INSTALLATION_TITLE: &str = "installation_title";

/// `SettingForm`'s administrator email, required, an email address.
pub const ADMINISTRATOR_EMAIL: &str = "administrator_email";

/// `SettingForm`'s time zone, required, one of [`TIME_ZONES`].
pub const TIME_ZONE: &str = "time_zone";

/// `SettingForm`'s results per page, required, digits.
pub const PAGINATION_PER_PAGE: &str = "pagination_per_page";

/// `SettingForm`'s switch that starts a new item set private.
pub const DEFAULT_TO_PRIVATE_ITEM_SETS: &str = "default_to_private_item_sets";

/// `SettingForm`'s switch for new-version notices.
pub const VERSION_NOTIFICATIONS: &str = "version_notifications";

/// `SettingForm`'s "Index full-text search" box: `true` starts [`INDEX_JOB`].
/// Never stored.
pub const INDEX_FULLTEXT_SEARCH: &str = "index_fulltext_search";

/// The member of a `PATCH` answer naming the index job that write composed.
pub const INDEX_FULLTEXT_SEARCH_JOB: &str = "index_fulltext_search_job";

/// The job [`INDEX_FULLTEXT_SEARCH`] asks for.
const INDEX_JOB: &str = "Omeka\\Job\\IndexFulltextSearch";

/// The title when no row holds one: the port's name, as upstream's is `Omeka S`.
pub const INSTALLATION_TITLE_DEFAULT: &str = "Romeka S";

/// `Paginator::PER_PAGE`, the page size when no row holds one.
pub const PAGINATION_PER_PAGE_DEFAULT: u64 = 25;

/// `SettingForm`'s time zone when no row holds one.
pub const TIME_ZONE_DEFAULT: &str = "UTC";

/// Days a bulk delete keeps its items in the trash before a purge empties it
/// (`crate::bulk::trash`). Port-only; upstream deletes at once.
pub const TRASH_DAYS: &str = "romeka_trash_days";

/// How long the trash keeps a bulk delete's items when no row says otherwise.
pub const TRASH_DAYS_DEFAULT: u64 = 30;

/// The defaults of the four upload counts: 2 GiB, 50 GiB, 30 days, 7 days.
pub const UPLOAD_DEFAULTS: UploadSettings = UploadSettings {
    max_file: 2 * 1024 * 1024 * 1024,
    max_total: 50 * 1024 * 1024 * 1024,
    staging_keep_days: 30,
    draft_staging_keep_days: 7,
};

/// The upload limits and the staging retention as they apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UploadSettings {
    pub max_file: u64,
    pub max_total: u64,
    pub staging_keep_days: u64,
    pub draft_staging_keep_days: u64,
}

/// What a setting's value may be on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shape {
    /// A string; an empty string removes the row.
    Text,
    /// `true` or `false`; `false` removes the row, because it is the default.
    Flag,
    /// A switch whose default is on: `true` removes the row, `false` stores it.
    OptOut,
    /// A list of strings; an empty list removes the row.
    Names,
    /// A list of strings, stored even when empty, because an empty allow
    /// list refuses every file. Each entry is trimmed, and empty and repeated
    /// entries are dropped, as `SettingForm`'s input filter does.
    AllowList,
    /// A whole number above zero; no row means the key's default.
    Count,
    /// Saved lists, [`SAVED_LISTS`]; an empty list removes the row.
    SavedLists,
    /// A string that is not empty once trimmed, as a `required` text field.
    Required,
    /// A required email address.
    Email,
    /// A required name from [`TIME_ZONES`].
    TimeZone,
    /// `true` asks for an action and `false` asks for none; never stored.
    Request,
}

/// The user keys the API reads and writes. Each one has a field in the admin.
pub const USER_SETTINGS: &[&str] = &[LOCALE, HIDE_LESSONS, LESSONS_SEEN, SAVED_LISTS];

/// The global keys the API reads and writes.
pub const GLOBAL_SETTINGS: &[&str] = &[
    LOCALE,
    MEDIA_ALT_TEXT_PROPERTY,
    MEDIA_TYPE_WHITELIST,
    EXTENSION_WHITELIST,
    DISABLE_FILE_VALIDATION,
    IMPORT_ALLOW_PRIVATE_URLS,
    IMPORT_UPLOAD_MAX_FILE,
    IMPORT_UPLOAD_MAX_TOTAL,
    IMPORT_STAGING_KEEP_DAYS,
    IMPORT_DRAFT_STAGING_KEEP_DAYS,
    ANNOTATIONS_PUBLIC,
    TRASH_DAYS,
    INSTALLATION_TITLE,
    ADMINISTRATOR_EMAIL,
    TIME_ZONE,
    PAGINATION_PER_PAGE,
    DEFAULT_TO_PRIVATE_ITEM_SETS,
    VERSION_NOTIFICATIONS,
    INDEX_FULLTEXT_SEARCH,
];

fn shape(key: &str) -> Shape {
    match key {
        HIDE_LESSONS
        | DISABLE_FILE_VALIDATION
        | IMPORT_ALLOW_PRIVATE_URLS
        | DEFAULT_TO_PRIVATE_ITEM_SETS
        | VERSION_NOTIFICATIONS => Shape::Flag,
        INSTALLATION_TITLE => Shape::Required,
        ADMINISTRATOR_EMAIL => Shape::Email,
        TIME_ZONE => Shape::TimeZone,
        INDEX_FULLTEXT_SEARCH => Shape::Request,
        ANNOTATIONS_PUBLIC => Shape::OptOut,
        LESSONS_SEEN => Shape::Names,
        SAVED_LISTS => Shape::SavedLists,
        MEDIA_TYPE_WHITELIST | EXTENSION_WHITELIST => Shape::AllowList,
        IMPORT_UPLOAD_MAX_FILE
        | IMPORT_UPLOAD_MAX_TOTAL
        | IMPORT_STAGING_KEEP_DAYS
        | IMPORT_DRAFT_STAGING_KEEP_DAYS
        | TRASH_DAYS
        | PAGINATION_PER_PAGE => Shape::Count,
        _ => Shape::Text,
    }
}

/// The member a user's settings travel in.
pub const USER_SETTINGS_MEMBER: &str = "o:user_settings";

/// One write a settings map asks for: a value to store, or `None` to remove the row.
type Change = (&'static str, Option<Value>);

/// The admin locale for a signed-in user: their `locale` setting, else the
/// global one, else `None`. An empty string counts as unset, because upstream
/// tests `!$locale`.
///
/// # Errors
/// [`ApiError::Internal`] when a row cannot be read.
pub async fn admin_locale(pool: &DbPool, user: UserId) -> Result<Option<String>, ApiError> {
    let own =
        with_db!(pool, |db| UserSettingRepo::new(db).get(user, LOCALE).await).map_err(db_error)?;
    if let Some(locale) = non_empty(own) {
        return Ok(Some(locale));
    }
    let global = with_db!(pool, |db| SettingRepo::new(db).get(LOCALE).await).map_err(db_error)?;
    Ok(non_empty(global))
}

/// `MediaRepresentation::altTextResolved` (`MediaRepresentation.php:271`): the
/// media's stored alt text, else its first value on the property
/// [`MEDIA_ALT_TEXT_PROPERTY`] names, else none.
///
/// The fallback reads the value's own text, as the representation's `value()`
/// does, from the first value `visibility` may see: upstream's `value()` reads
/// the resource's values through `ValueVisibilityFilter`. It applies no
/// language filter.
///
/// # Errors
/// [`DbError`] when the setting or a value row cannot be read.
pub async fn media_alt_text(
    pool: &DbPool,
    catalog: &Catalog,
    media: &MediaRow,
    visibility: MediaVisibility,
) -> Result<Option<String>, DbError> {
    let property = alt_text_property(pool, catalog).await?;
    media_alt_text_on(pool, property, media, visibility).await
}

/// The property [`MEDIA_ALT_TEXT_PROPERTY`] names, `None` when it names none.
///
/// # Errors
/// [`DbError`] when the setting cannot be read.
pub async fn alt_text_property(
    pool: &DbPool,
    catalog: &Catalog,
) -> Result<Option<PropertyId>, DbError> {
    let term = setting(pool, MEDIA_ALT_TEXT_PROPERTY).await?;
    Ok(term
        .as_ref()
        .and_then(Value::as_str)
        .and_then(|term| catalog.property_id(term)))
}

/// [`media_alt_text`] for a caller with many media, which reads [`alt_text_property`] once.
///
/// # Errors
/// [`DbError`] when a value row cannot be read.
pub async fn media_alt_text_on(
    pool: &DbPool,
    property: Option<PropertyId>,
    media: &MediaRow,
    visibility: MediaVisibility,
) -> Result<Option<String>, DbError> {
    let mut values = Vec::new();
    if let Some(property) = property
        && media.alt_text.as_deref().is_none_or(str::is_empty)
    {
        values = with_db!(pool, |db| ValueRepo::new(db)
            .list_for_property(media.resource.id, property)
            .await)?;
        values.retain(|value| visibility.sees_value(value.is_public, media.resource.owner_id));
    }
    Ok(alt_text_from(media, property, &values))
}

/// [`media_alt_text_on`] from the values of the media that the reader may see, in id order.
pub(crate) fn alt_text_from(
    media: &MediaRow,
    property: Option<PropertyId>,
    values: &[ValueRow],
) -> Option<String> {
    let stored = media.alt_text.clone();
    if stored.as_deref().is_some_and(|text| !text.is_empty()) {
        return stored;
    }
    property
        .and_then(|property| values.iter().find(|value| value.property_id == property))
        .and_then(|value| value.value.clone())
        .or(stored)
}

/// A user's API settings as one map, `None` when the user stores none.
/// `reader` is who reads them: [`SAVED_LISTS`] is the user's own, so another
/// reader's map leaves it out.
///
/// # Errors
/// [`ApiError::Internal`] when a row cannot be read.
pub async fn load_user(
    pool: &DbPool,
    user: UserId,
    reader: Option<UserId>,
) -> Result<Option<Value>, ApiError> {
    let mut map = Map::new();
    let own = reader == Some(user);
    for key in USER_SETTINGS
        .iter()
        .filter(|key| own || **key != SAVED_LISTS)
    {
        if let Some(value) =
            with_db!(pool, |db| UserSettingRepo::new(db).get(user, key).await).map_err(db_error)?
        {
            map.insert((*key).to_string(), value);
        }
    }
    Ok((!map.is_empty()).then_some(Value::Object(map)))
}

/// Validate an `o:user_settings` member into the writes it asks for. The caller
/// validates before it writes the user row and stores after, so a refused map
/// leaves the user as it was.
///
/// # Errors
/// [`ApiError::Validation`], keyed by `o:user_settings`, for a member that is
/// not an object, a key the API does not expose, or a value of the wrong shape.
pub fn parse_user(value: &Value) -> Result<Vec<Change>, ApiError> {
    parse_map(USER_SETTINGS_MEMBER, USER_SETTINGS, value)
}

/// Apply the writes [`parse_user`] returned.
///
/// # Errors
/// [`ApiError::Internal`] for a storage failure.
pub async fn store_user(pool: &DbPool, user: UserId, changes: &[Change]) -> Result<(), ApiError> {
    for (key, value) in changes {
        match value {
            Some(value) => with_db!(pool, |db| UserSettingRepo::new(db)
                .set(user, key, value)
                .await)
            .map_err(db_error)?,
            None => {
                with_db!(pool, |db| UserSettingRepo::new(db).delete(user, key).await)
                    .map_err(db_error)?;
            }
        }
    }
    Ok(())
}

/// The file validation settings as they apply, upstream's
/// `ValidatorFactory`: each list as stored, else upstream's default, and the
/// switch by PHP truthiness, because an adopted Omeka S database stores the
/// checkbox as `"1"` or `"0"`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FileSettings {
    media_types: Vec<String>,
    extensions: Vec<String>,
    disabled: bool,
}

impl FileSettings {
    async fn load(pool: &DbPool) -> Result<Self, DbError> {
        let list = |stored: Option<Value>, default: &[&str]| match stored {
            Some(Value::Array(names)) => names
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect(),
            _ => default.iter().map(|name| (*name).to_string()).collect(),
        };
        Ok(Self {
            media_types: list(
                setting(pool, MEDIA_TYPE_WHITELIST).await?,
                DEFAULT_MEDIA_TYPES,
            ),
            extensions: list(
                setting(pool, EXTENSION_WHITELIST).await?,
                DEFAULT_EXTENSIONS,
            ),
            disabled: setting(pool, DISABLE_FILE_VALIDATION)
                .await?
                .is_some_and(|value| php_truthy(&value)),
        })
    }
}

/// The file validation every ingest path checks a file against.
///
/// # Errors
/// [`DbError`] when a setting row cannot be read.
pub async fn file_validation(pool: &DbPool) -> Result<FileValidation, DbError> {
    let settings = FileSettings::load(pool).await?;
    Ok(if settings.disabled {
        FileValidation::Disabled
    } else {
        FileValidation::Allow {
            media_types: settings.media_types,
            extensions: settings.extensions,
        }
    })
}

/// The address policy every fetch an ingester makes runs under: private
/// ranges only when the operator stored [`IMPORT_ALLOW_PRIVATE_URLS`].
///
/// # Errors
/// [`DbError`] when the setting row cannot be read.
pub async fn address_policy(pool: &DbPool) -> Result<AddressPolicy, DbError> {
    Ok(if allows_private_urls(pool).await? {
        AddressPolicy::AllowPrivate
    } else {
        AddressPolicy::PublicOnly
    })
}

/// Whether visitors without the media-update grant may read notes: every value
/// except a stored `false` means on, so a site that never saved the setting
/// shows its notes ([`ANNOTATIONS_PUBLIC`]).
///
/// # Errors
/// [`DbError`] when the setting row cannot be read.
pub async fn annotations_public(pool: &DbPool) -> Result<bool, DbError> {
    Ok(setting(pool, ANNOTATIONS_PUBLIC)
        .await?
        .is_none_or(|value| php_truthy(&value)))
}

/// The upload limits and the staging retention: each count as stored, else
/// its [`UPLOAD_DEFAULTS`] value. A stored value that is not a whole number
/// above zero reads as the default, so a hand-edited row cannot switch a
/// limit off.
///
/// # Errors
/// [`DbError`] when a setting row cannot be read.
pub async fn upload_settings(pool: &DbPool) -> Result<UploadSettings, DbError> {
    let count =
        |stored: Option<Value>, default: u64| stored.as_ref().and_then(count_of).unwrap_or(default);
    Ok(UploadSettings {
        max_file: count(
            setting(pool, IMPORT_UPLOAD_MAX_FILE).await?,
            UPLOAD_DEFAULTS.max_file,
        ),
        max_total: count(
            setting(pool, IMPORT_UPLOAD_MAX_TOTAL).await?,
            UPLOAD_DEFAULTS.max_total,
        ),
        staging_keep_days: count(
            setting(pool, IMPORT_STAGING_KEEP_DAYS).await?,
            UPLOAD_DEFAULTS.staging_keep_days,
        ),
        draft_staging_keep_days: count(
            setting(pool, IMPORT_DRAFT_STAGING_KEEP_DAYS).await?,
            UPLOAD_DEFAULTS.draft_staging_keep_days,
        ),
    })
}

/// Days the trash keeps a bulk delete's items ([`TRASH_DAYS`]), its default
/// when no row holds a whole number above zero.
///
/// # Errors
/// [`DbError`] when the setting row cannot be read.
pub async fn trash_days(pool: &DbPool) -> Result<u64, DbError> {
    Ok(setting(pool, TRASH_DAYS)
        .await?
        .as_ref()
        .and_then(count_of)
        .unwrap_or(TRASH_DAYS_DEFAULT))
}

/// The `time_zone` setting, or `UTC` when the stored value is none of [`TIME_ZONES`].
///
/// # Errors
/// [`DbError`] when the setting row cannot be read.
pub async fn time_zone(pool: &DbPool) -> Result<String, DbError> {
    Ok(non_empty(setting(pool, TIME_ZONE).await?)
        .filter(|zone| TIME_ZONES.contains(&zone.as_str()))
        .unwrap_or_else(|| TIME_ZONE_DEFAULT.to_string()))
}

/// The four settings that shape screens outside the Settings page, as they
/// apply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installation {
    pub title: String,
    pub per_page: u64,
    pub time_zone: String,
    pub default_private_item_sets: bool,
}

/// [`Installation`]: each setting as stored, else its default. A stored value
/// of the wrong shape reads as the default, so a hand-edited row cannot break
/// every screen.
///
/// # Errors
/// [`DbError`] when a setting row cannot be read.
pub async fn installation(pool: &DbPool) -> Result<Installation, DbError> {
    Ok(Installation {
        title: installation_title(pool).await?,
        per_page: pagination_per_page(pool).await?,
        time_zone: time_zone(pool).await?,
        default_private_item_sets: setting(pool, DEFAULT_TO_PRIVATE_ITEM_SETS)
            .await?
            .is_some_and(|value| php_truthy(&value)),
    })
}

/// `$setting('installation_title', ...)`: the stored title, else
/// [`INSTALLATION_TITLE_DEFAULT`].
///
/// # Errors
/// [`DbError`] when the setting row cannot be read.
pub async fn installation_title(pool: &DbPool) -> Result<String, DbError> {
    Ok(non_empty(setting(pool, INSTALLATION_TITLE).await?)
        .filter(|title| !title.trim().is_empty())
        .unwrap_or_else(|| INSTALLATION_TITLE_DEFAULT.to_string()))
}

/// `PaginatorFactory`: the stored page size, else
/// [`PAGINATION_PER_PAGE_DEFAULT`]. An adopted database stores it as digits.
///
/// # Errors
/// [`DbError`] when the setting row cannot be read.
pub async fn pagination_per_page(pool: &DbPool) -> Result<u64, DbError> {
    Ok(setting(pool, PAGINATION_PER_PAGE)
        .await?
        .as_ref()
        .and_then(count_of)
        .unwrap_or(PAGINATION_PER_PAGE_DEFAULT))
}

/// `GET /api/romeka/installation`: [`Installation`] for any caller, signed in
/// or not. Each value shapes what every caller already sees (the title on
/// every page, the page size of every list, the time of every date) or what a
/// new item set's form starts with. None of them describes a record.
///
/// # Errors
/// [`ApiError::Internal`] when a row cannot be read.
pub async fn read_installation(api: &Api<'_>) -> Result<ApiResponse, ApiError> {
    let facts = installation(api.pool()).await.map_err(db_error)?;
    let document = serde_json::json!({
        INSTALLATION_TITLE: facts.title,
        PAGINATION_PER_PAGE: facts.per_page,
        TIME_ZONE: facts.time_zone,
        DEFAULT_TO_PRIVATE_ITEM_SETS: facts.default_private_item_sets,
    });
    Ok(ApiResponse::document(serialize(&document)?))
}

/// `GET /api/romeka/time-zones`: [`TIME_ZONES`], the names a `time_zone`
/// write accepts, in `SettingForm`'s order.
///
/// # Errors
/// [`ApiError::Internal`] when the list cannot be serialised.
pub fn read_time_zones() -> Result<ApiResponse, ApiError> {
    Ok(ApiResponse::document(serialize(&Value::from(TIME_ZONES))?))
}

/// A whole number above zero, as a JSON number or a string of digits.
fn count_of(value: &Value) -> Option<u64> {
    match value {
        Value::Number(number) => number.as_u64(),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
    .filter(|count| *count > 0)
}

async fn allows_private_urls(pool: &DbPool) -> Result<bool, DbError> {
    Ok(setting(pool, IMPORT_ALLOW_PRIVATE_URLS)
        .await?
        .is_some_and(|value| php_truthy(&value)))
}

async fn setting(pool: &DbPool, id: &str) -> Result<Option<Value>, DbError> {
    with_db!(pool, |db| SettingRepo::new(db).get(id).await)
}

fn php_truthy(value: &Value) -> bool {
    match value {
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|number| number != 0.0),
        Value::String(text) => !text.is_empty() && text != "0",
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
        Value::Null => false,
    }
}

/// `GET /api/settings`: the global API settings as one map, for a global
/// admin. The three file validation settings, the private URL switch and the
/// annotation switch always answer, as they apply.
///
/// # Errors
/// [`ApiError::PermissionDenied`] for any other caller, [`ApiError::Internal`]
/// when a row cannot be read.
pub async fn read_global(api: &Api<'_>) -> Result<ApiResponse, ApiError> {
    authorize_global(api.actor())?;
    let map = global_map(api.pool()).await?;
    Ok(ApiResponse::document(serialize(&Value::Object(map))?))
}

async fn global_map(pool: &DbPool) -> Result<Map<String, Value>, ApiError> {
    let mut map = Map::new();
    if let Some(value) = setting(pool, LOCALE).await.map_err(db_error)? {
        map.insert(LOCALE.to_string(), value);
    }
    if let Some(value) = setting(pool, MEDIA_ALT_TEXT_PROPERTY)
        .await
        .map_err(db_error)?
    {
        map.insert(MEDIA_ALT_TEXT_PROPERTY.to_string(), value);
    }
    let files = FileSettings::load(pool).await.map_err(db_error)?;
    map.insert(MEDIA_TYPE_WHITELIST.to_string(), files.media_types.into());
    map.insert(EXTENSION_WHITELIST.to_string(), files.extensions.into());
    map.insert(DISABLE_FILE_VALIDATION.to_string(), files.disabled.into());
    map.insert(
        IMPORT_ALLOW_PRIVATE_URLS.to_string(),
        allows_private_urls(pool).await.map_err(db_error)?.into(),
    );
    map.insert(
        ANNOTATIONS_PUBLIC.to_string(),
        annotations_public(pool).await.map_err(db_error)?.into(),
    );
    let uploads = upload_settings(pool).await.map_err(db_error)?;
    for (key, value) in [
        (IMPORT_UPLOAD_MAX_FILE, uploads.max_file),
        (IMPORT_UPLOAD_MAX_TOTAL, uploads.max_total),
        (IMPORT_STAGING_KEEP_DAYS, uploads.staging_keep_days),
        (
            IMPORT_DRAFT_STAGING_KEEP_DAYS,
            uploads.draft_staging_keep_days,
        ),
    ] {
        map.insert(key.to_string(), value.into());
    }
    map.insert(
        TRASH_DAYS.to_string(),
        trash_days(pool).await.map_err(db_error)?.into(),
    );
    for key in [INSTALLATION_TITLE, ADMINISTRATOR_EMAIL] {
        if let Some(value) = setting(pool, key).await.map_err(db_error)? {
            map.insert(key.to_string(), value);
        }
    }
    let facts = installation(pool).await.map_err(db_error)?;
    map.insert(TIME_ZONE.to_string(), facts.time_zone.into());
    map.insert(PAGINATION_PER_PAGE.to_string(), facts.per_page.into());
    map.insert(
        DEFAULT_TO_PRIVATE_ITEM_SETS.to_string(),
        facts.default_private_item_sets.into(),
    );
    map.insert(
        VERSION_NOTIFICATIONS.to_string(),
        setting(pool, VERSION_NOTIFICATIONS)
            .await
            .map_err(db_error)?
            .is_some_and(|value| php_truthy(&value))
            .into(),
    );
    Ok(map)
}

/// `PATCH /api/settings`: merge a map into the global settings, for a global
/// admin, and answer the stored map. A key the map omits keeps its value; a
/// `null` or an empty string removes the row, except that a required field
/// refuses both.
///
/// `index_fulltext_search: true` composes the index job in `starting`, owned
/// by the caller. The answer names it as [`INDEX_FULLTEXT_SEARCH_JOB`], and the
/// returned id is the job the caller must start.
///
/// # Errors
/// [`ApiError::PermissionDenied`] for any other caller, a 400 for a body that
/// is not a JSON object, [`ApiError::Validation`] for a map [`read_global`]
/// could not have answered, [`ApiError::Internal`] for a storage failure.
pub async fn write_global(
    api: &Api<'_>,
    bytes: &[u8],
) -> Result<(ApiResponse, Option<JobId>), ApiError> {
    authorize_global(api.actor())?;
    let body: Value =
        serde_json::from_slice(bytes).map_err(|_| ApiError::bad_request(messages::JSON_SYNTAX))?;
    let mut index = false;
    for (key, value) in parse_map("settings", GLOBAL_SETTINGS, &body)? {
        if key == INDEX_FULLTEXT_SEARCH {
            index = value.is_some();
            continue;
        }
        match value {
            Some(value) => with_db!(api.pool(), |db| SettingRepo::new(db).set(key, &value).await)
                .map_err(db_error)?,
            None => {
                with_db!(api.pool(), |db| SettingRepo::new(db).delete(key).await)
                    .map_err(db_error)?;
            }
        }
    }
    let mut map = global_map(api.pool()).await?;
    let job = if index {
        let row = with_db!(api.pool(), |db| JobRepo::new(db)
            .create(&NewJob {
                owner_id: api.actor().user(),
                pid: None,
                status: Some("starting".to_string()),
                class: INDEX_JOB.to_string(),
                args: None,
                log: None,
                started: None,
            })
            .await)
        .map_err(db_error)?;
        map.insert(INDEX_FULLTEXT_SEARCH_JOB.to_string(), row.id.0.into());
        Some(row.id)
    } else {
        None
    };
    Ok((ApiResponse::document(serialize(&Value::Object(map))?), job))
}

fn authorize_global(actor: &Actor) -> Result<(), ApiError> {
    if actor.role() == Some("global_admin") {
        Ok(())
    } else {
        Err(ApiError::PermissionDenied {
            message: messages::SETTINGS_DENIED.to_string(),
        })
    }
}

fn parse_map(
    member: &str,
    known: &'static [&'static str],
    value: &Value,
) -> Result<Vec<Change>, ApiError> {
    let invalid = |message: String| {
        let mut errors = ValidationErrors::new();
        errors.insert(member.to_string(), vec![message]);
        ApiError::Validation(errors)
    };
    let Value::Object(map) = value else {
        return Err(invalid(messages::SETTINGS_NOT_OBJECT.to_string()));
    };
    let mut changes = Vec::with_capacity(map.len());
    for (key, stored) in map {
        let Some(name) = known.iter().find(|name| **name == key.as_str()) else {
            return Err(invalid(messages::setting_unavailable(key)));
        };
        let change = match (shape(name), stored) {
            (Shape::Required, Value::String(text)) if !text.trim().is_empty() => {
                Some(stored.clone())
            }
            (Shape::Required, _) => return Err(invalid(messages::setting_required(key))),
            (Shape::Email, Value::String(text)) if email_is_valid(text) => Some(stored.clone()),
            (Shape::Email, _) => return Err(invalid(messages::setting_not_email(key))),
            (Shape::TimeZone, Value::String(zone)) if TIME_ZONES.contains(&zone.as_str()) => {
                Some(stored.clone())
            }
            (Shape::TimeZone, _) => return Err(invalid(messages::setting_not_time_zone(key))),
            (Shape::Request, Value::Bool(true)) => Some(stored.clone()),
            (Shape::Request, Value::Bool(false) | Value::Null) => None,
            (Shape::Request, _) => return Err(invalid(messages::setting_not_flag(key))),
            (_, Value::Null) => None,
            (Shape::Text, Value::String(text)) if text.is_empty() => None,
            (Shape::Flag, Value::Bool(false)) => None,
            (Shape::OptOut, Value::Bool(true)) => None,
            (Shape::Names, Value::Array(names)) if names.is_empty() => None,
            (Shape::Text, Value::String(_)) | (Shape::Flag, Value::Bool(true)) => {
                Some(stored.clone())
            }
            // The switch's off value is the one a row must keep, because its
            // absent state is on.
            (Shape::OptOut, Value::Bool(false)) => Some(stored.clone()),
            (Shape::Names, Value::Array(names)) if names.iter().all(Value::is_string) => {
                Some(stored.clone())
            }
            (Shape::AllowList, Value::Array(names)) if names.iter().all(Value::is_string) => {
                Some(allow_list(names))
            }
            (Shape::Count, Value::Number(number))
                if number.as_u64().is_some_and(|count| count > 0) =>
            {
                Some(stored.clone())
            }
            (Shape::Text, _) => return Err(invalid(messages::setting_not_text(key))),
            (Shape::Flag | Shape::OptOut, _) => {
                return Err(invalid(messages::setting_not_flag(key)));
            }
            (Shape::Names | Shape::AllowList, _) => {
                return Err(invalid(messages::setting_not_names(key)));
            }
            (Shape::Count, _) => return Err(invalid(messages::setting_not_count(key))),
            (Shape::SavedLists, Value::Array(lists)) if lists.is_empty() => None,
            (Shape::SavedLists, _) => Some(saved_lists(stored).ok_or_else(|| {
                invalid(messages::setting_not_saved_lists(key, MOST_SAVED_LISTS))
            })?),
        };
        changes.push((*name, change));
    }
    Ok(changes)
}

/// `SettingForm`'s filter for the two allow lists: trim each entry, drop the
/// empty ones and the repeats, keep the first order.
fn allow_list(names: &[Value]) -> Value {
    let mut kept: Vec<String> = Vec::with_capacity(names.len());
    for name in names.iter().filter_map(Value::as_str).map(str::trim) {
        if !name.is_empty() && !kept.iter().any(|seen| seen == name) {
            kept.push(name.to_string());
        }
    }
    kept.into()
}

/// A [`SAVED_LISTS`] value as it is stored: each name trimmed, or `None` when
/// it is not a list of at most [`MOST_SAVED_LISTS`] objects of exactly a
/// non-empty `name` and a `query`, with no name twice.
fn saved_lists(value: &Value) -> Option<Value> {
    let lists = value
        .as_array()
        .filter(|lists| lists.len() <= MOST_SAVED_LISTS)?;
    let mut kept: Vec<Value> = Vec::with_capacity(lists.len());
    let mut names: Vec<&str> = Vec::with_capacity(lists.len());
    for list in lists {
        let object = list.as_object().filter(|object| object.len() == 2)?;
        let name = object.get("name")?.as_str()?.trim();
        let query = object.get("query")?.as_str()?;
        if name.is_empty()
            || name.chars().count() > LONGEST_LIST_NAME
            || query.len() > LONGEST_LIST_QUERY
            || names.contains(&name)
        {
            return None;
        }
        names.push(name);
        kept.push(serde_json::json!({ "name": name, "query": query }));
    }
    Some(kept.into())
}

fn non_empty(value: Option<Value>) -> Option<String> {
    match value {
        Some(Value::String(text)) if !text.is_empty() => Some(text),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use serde_json::json;

    #[test]
    fn a_map_names_only_the_exposed_keys_and_strings() {
        assert_eq!(
            parse_user(&json!({"locale": "es"})).unwrap(),
            vec![(LOCALE, Some(json!("es")))]
        );
        assert_eq!(
            parse_user(&json!({"locale": ""})).unwrap(),
            vec![(LOCALE, None)],
            "an empty locale is the Default option, which removes the row"
        );
        assert!(parse_user(&json!({"default_resource_template": 1})).is_err());
        assert!(parse_user(&json!({"locale": 3})).is_err());
        assert!(parse_user(&json!(["locale"])).is_err());
    }

    #[test]
    fn an_allow_list_is_trimmed_and_kept_even_when_empty() {
        assert_eq!(
            parse_map(
                "settings",
                GLOBAL_SETTINGS,
                &json!({"extension_whitelist": [" pdf", "jpg", "", "pdf"]})
            )
            .unwrap(),
            vec![(EXTENSION_WHITELIST, Some(json!(["pdf", "jpg"])))]
        );
        assert_eq!(
            parse_map(
                "settings",
                GLOBAL_SETTINGS,
                &json!({"media_type_whitelist": []})
            )
            .unwrap(),
            vec![(MEDIA_TYPE_WHITELIST, Some(json!([])))],
            "an empty list refuses every file, so it is stored"
        );
        assert_eq!(
            parse_map(
                "settings",
                GLOBAL_SETTINGS,
                &json!({"media_type_whitelist": null})
            )
            .unwrap(),
            vec![(MEDIA_TYPE_WHITELIST, None)],
            "null removes the row, which restores the default"
        );
        assert!(
            parse_map(
                "settings",
                GLOBAL_SETTINGS,
                &json!({"extension_whitelist": "pdf,jpg"})
            )
            .is_err()
        );
    }

    #[test]
    fn an_upload_count_is_a_whole_number_above_zero() {
        assert_eq!(
            parse_map(
                "settings",
                GLOBAL_SETTINGS,
                &json!({"import_upload_max_file": 1_048_576})
            )
            .unwrap(),
            vec![(IMPORT_UPLOAD_MAX_FILE, Some(json!(1_048_576)))]
        );
        assert_eq!(
            parse_map(
                "settings",
                GLOBAL_SETTINGS,
                &json!({"import_staging_keep_days": null})
            )
            .unwrap(),
            vec![(IMPORT_STAGING_KEEP_DAYS, None)],
            "null restores the default"
        );
        for refused in [json!(0), json!(-1), json!(1.5), json!("30"), json!(true)] {
            assert!(
                parse_map(
                    "settings",
                    GLOBAL_SETTINGS,
                    &json!({"import_draft_staging_keep_days": refused})
                )
                .is_err(),
                "{refused}"
            );
        }
        assert_eq!(
            count_of(&json!("12")),
            Some(12),
            "a stored string of digits reads"
        );
        assert_eq!(count_of(&json!(0)), None, "zero reads as the default");
    }

    #[test]
    fn the_annotation_switch_stores_only_its_off_value() {
        let parse = |value: Value| {
            parse_map(
                "settings",
                GLOBAL_SETTINGS,
                &json!({ ANNOTATIONS_PUBLIC: value }),
            )
        };
        assert_eq!(
            parse(json!(false)).unwrap(),
            vec![(ANNOTATIONS_PUBLIC, Some(json!(false)))],
            "off is a stored row, because the absent state is on"
        );
        assert_eq!(
            parse(json!(true)).unwrap(),
            vec![(ANNOTATIONS_PUBLIC, None)],
            "on is the default, so the row goes"
        );
        assert_eq!(
            parse(Value::Null).unwrap(),
            vec![(ANNOTATIONS_PUBLIC, None)]
        );
        assert!(parse(json!("false")).is_err());
    }

    #[test]
    fn the_lesson_keys_are_user_settings_of_their_own_shape() {
        // The writes are independent rows, so their order is not part of the answer.
        let sorted = |value: Value| {
            let mut changes = parse_user(&value).unwrap();
            changes.sort_by_key(|(key, _)| *key);
            changes
        };
        assert_eq!(
            sorted(json!({"romeka_lessons_seen": ["term"], "romeka_hide_lessons": true})),
            vec![
                (HIDE_LESSONS, Some(json!(true))),
                (LESSONS_SEEN, Some(json!(["term"]))),
            ]
        );
        assert_eq!(
            sorted(json!({"romeka_lessons_seen": [], "romeka_hide_lessons": false})),
            vec![(HIDE_LESSONS, None), (LESSONS_SEEN, None)],
            "the default value removes the row"
        );
        assert!(parse_user(&json!({"romeka_lessons_seen": [1]})).is_err());
        assert!(parse_user(&json!({"romeka_hide_lessons": "true"})).is_err());
        assert!(parse_user(&json!({"locale": true})).is_err());
        assert!(
            parse_map(
                "settings",
                GLOBAL_SETTINGS,
                &json!({"romeka_hide_lessons": true})
            )
            .is_err(),
            "lessons are a user setting only"
        );
    }
}
