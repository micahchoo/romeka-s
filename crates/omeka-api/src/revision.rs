//! The revision of a record on the wire, and the save that names the one it replaces (Romeka
//! additions).
//!
//! A signed-in read of one record answers `romeka_revision`, a text that the client keeps
//! as it is. A save that sends it back as `romeka_replaces` is refused with 409 when the
//! record was saved since; the answer names when, by whom, and the revision that is stored now. A
//! save without the member is never refused, so an upstream client behaves as it does upstream.
//!
//! The two names differ on purpose. A script that reads a document, changes it and sends the whole
//! of it back, twice, would otherwise refuse its own second save.

use chrono::NaiveDateTime;
use omeka_db::ids::{PageId, UserId};
use omeka_db::repos::{PageVersionRepo, ResourceRepo, RevisionRepo, SiteRepo};
use omeka_db::rows::{Counted, LastSave, Revision, Saver};
use omeka_db::with_db;
use serde_json::Value;

use crate::errors::{ApiError, StaleError, ValidationErrors};
use crate::messages;
use crate::read::{Api, db_error, jsonld_date};
use crate::write::body::Payload;

/// The revision of the document that a read answers.
pub(crate) const READ: &str = "romeka_revision";
/// The save's claim: the `romeka_revision` its person saw.
pub const REPLACES: &str = "romeka_replaces";

/// Who the request saves as, and the state it replaces.
pub(crate) fn saver(api: &Api<'_>, payload: &Payload) -> Result<Saver, ApiError> {
    let replaces = match payload.get(REPLACES) {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => Some(text.parse().map_err(|_| unreadable())?),
        Some(_) => return Err(unreadable()),
    };
    Ok(Saver {
        user: api.actor().user(),
        replaces,
    })
}

fn unreadable() -> ApiError {
    ApiError::Validation(ValidationErrors::from([(
        REPLACES.to_string(),
        vec![messages::NOT_A_REVISION.to_string()],
    )]))
}

/// The number that a save gave the record, when it named the one before. An answer to that save
/// carries this number and not the newest: another save may have come in between, and a form that
/// keeps its own text must not take that save's number.
pub(crate) fn number_after(saver: &Saver) -> Option<u64> {
    saver.replaces.map(|seen| seen.number + 1)
}

/// The number for the document of one record, `None` for a visitor: only a save needs it.
///
/// Call it before the record is read. A save that comes between the two then gives an old number to
/// a new document, whose next save is refused without need. The other order would let it pass.
pub(crate) async fn number(
    api: &Api<'_>,
    record: Counted,
    known: Option<u64>,
) -> Result<Option<u64>, ApiError> {
    if api.actor().user().is_none() {
        return Ok(None);
    }
    match known {
        Some(number) => Ok(Some(number)),
        None => Ok(Some(last(api, record).await?.map_or(0, |save| save.number))),
    }
}

/// [`number`] for a site page. Each save of a page makes a version, whose number counts already, so
/// a page has no row in `romeka_revision`.
pub(crate) async fn page_number(
    api: &Api<'_>,
    page: PageId,
    known: Option<u64>,
) -> Result<Option<u64>, ApiError> {
    if api.actor().user().is_none() {
        return Ok(None);
    }
    match known {
        Some(number) => Ok(Some(number)),
        None => with_db!(api.pool(), |db| PageVersionRepo::new(db).last(page).await)
            .map(|number| Some(u64::from(number)))
            .map_err(db_error),
    }
}

/// `romeka_revision` of a document with this number.
pub(crate) fn member(number: Option<u64>, modified: Option<NaiveDateTime>) -> Option<String> {
    number.map(|number| Revision { number, modified }.to_string())
}

async fn last(api: &Api<'_>, record: Counted) -> Result<Option<LastSave>, ApiError> {
    with_db!(api.pool(), |db| RevisionRepo::new(db).last(record).await).map_err(db_error)
}

/// The 409 for a save of an old state: what is stored now, when it was saved and by whom.
pub(crate) async fn stale(api: &Api<'_>, record: Counted) -> ApiError {
    match describe(api, record).await {
        Ok(error) => ApiError::Stale(Box::new(error)),
        Err(error) => error,
    }
}

/// The 409 for a site page: `last` is its last version, `saved_by` who made the stored state.
pub(crate) async fn stale_page(
    api: &Api<'_>,
    modified: Option<NaiveDateTime>,
    saved_by: Option<UserId>,
    last: u32,
) -> ApiError {
    let user = match saved_by {
        Some(id) => match crate::page_history::user_ref(api, id).await {
            Ok(user) => user,
            Err(error) => return error,
        },
        None => None,
    };
    ApiError::Stale(Box::new(StaleError {
        error: messages::PAGE_SAVED_SINCE_OPENED.to_string(),
        modified: modified.map(jsonld_date),
        user,
        revision: Revision {
            number: last.into(),
            modified,
        }
        .to_string(),
    }))
}

async fn describe(api: &Api<'_>, record: Counted) -> Result<StaleError, ApiError> {
    // The number first, for the reason that `number` gives.
    let last = last(api, record).await?;
    let modified = modified(api, record).await?;
    // A bulk run, an import or Omeka S wrote last: nobody is named rather than the wrong person.
    let named = last.filter(|save| save.made(modified));
    let user = match named.and_then(|save| save.user) {
        Some(id) => crate::page_history::user_ref(api, id).await?,
        None => None,
    };
    Ok(StaleError {
        error: messages::RECORD_SAVED_SINCE_OPENED.to_string(),
        modified: modified.or(named.map(|save| save.saved)).map(jsonld_date),
        user,
        revision: Revision {
            number: last.map_or(0, |save| save.number),
            modified,
        }
        .to_string(),
    })
}

/// When the record says it last changed.
async fn modified(api: &Api<'_>, record: Counted) -> Result<Option<NaiveDateTime>, ApiError> {
    Ok(match record {
        Counted::Resource(id) => with_db!(api.pool(), |db| ResourceRepo::new(db).get(id).await)
            .map_err(db_error)?
            .and_then(|row| row.modified),
        Counted::Site(id) => with_db!(api.pool(), |db| SiteRepo::new(db).get(id).await)
            .map_err(db_error)?
            .and_then(|row| row.modified),
        Counted::Template(_) | Counted::TermList(_) => None,
    })
}
