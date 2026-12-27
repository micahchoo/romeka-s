//! A create that is sent twice and makes one record (a Romeka addition).
//!
//! An answer can be lost on its way while the record is stored. The person sees an error and saves
//! again, and without a key that makes a second record. A create that comes with `Idempotency-Key`
//! stores the key beside its record, in one transaction. Then the same request again answers the
//! record that is there, and a request with the same key and another body is refused with 409, which
//! names the record: the client saves its newer text there as an update.
//!
//! The records are those that nothing else tells apart. A site, a page, a user, a vocabulary, a
//! class, a field, an item type and a term list have a name that is unique, so the second create
//! fails.

use chrono::{Duration, NaiveDateTime};
use omeka_db::repos::{RequestKeyRepo, ResourceRepo};
use omeka_db::rows::{MadeByKey, RequestKey, Revision};
use omeka_db::{DbError, DbPool, with_db};
use sha2::{Digest, Sha256};

use crate::annotation::IdempotencyKey;
use crate::errors::{ApiError, CreatedBefore};
use crate::messages;
use crate::read::{Api, ApiResponse, db_error};
use crate::write::body::RequestBody;

/// The resources whose create takes a key. The others ignore it.
pub(crate) const TAKES_KEY: [&str; 3] = ["items", "item_sets", "media"];

/// How long a key is kept. A person who comes back to an open form after a night still gets one
/// record.
const KEPT_HOURS: i64 = 24;

/// Create a record, or answer the one that `key` made before.
pub(crate) async fn create(
    api: &Api<'_>,
    resource: &str,
    body: RequestBody,
    key: Option<&IdempotencyKey>,
) -> Result<ApiResponse, ApiError> {
    let key = match (key, api.actor().user()) {
        (Some(key), Some(user)) if TAKES_KEY.contains(&resource) => Some(RequestKey {
            user,
            key: key.as_str().to_string(),
            body_hash: hash(resource, &body)?,
        }),
        _ => None,
    };
    let Some(key) = key else {
        return crate::write::create(api, resource, &body.payload, body.uploads, None).await;
    };
    if let Some(made) = made(api, &key).await? {
        return repeated(api, resource, &key, made).await;
    }
    let first = crate::write::create(api, resource, &body.payload, body.uploads, Some(&key)).await;
    match first {
        // The other request with this key may have finished in the meantime. An internal error says
        // nothing about that: it can come after this request stored its record.
        Err(error) if !matches!(error, ApiError::Internal { .. }) => match made(api, &key).await? {
            Some(made) => repeated(api, resource, &key, made).await,
            None => Err(error),
        },
        done => done,
    }
}

/// Remove the keys that are a day old, and say how many.
///
/// # Errors
/// [`DbError`] when the rows cannot be removed.
pub async fn sweep(pool: &DbPool, now: NaiveDateTime) -> Result<u64, DbError> {
    let before = now - Duration::hours(KEPT_HOURS);
    with_db!(pool, |db| RequestKeyRepo::new(db)
        .forget_before(before)
        .await)
}

async fn made(api: &Api<'_>, key: &RequestKey) -> Result<Option<MadeByKey>, ApiError> {
    with_db!(api.pool(), |db| RequestKeyRepo::new(db).made(key).await).map_err(db_error)
}

/// The answer to a request whose key made a record. One that is deleted since is a 404: a repeat
/// must not bring it back.
async fn repeated(
    api: &Api<'_>,
    resource: &str,
    key: &RequestKey,
    made: MadeByKey,
) -> Result<ApiResponse, ApiError> {
    if made.body_hash == key.body_hash {
        return api.read_member(resource, &made.target.0.to_string()).await;
    }
    let row = with_db!(api.pool(), |db| ResourceRepo::new(db)
        .get(made.target)
        .await)
    .map_err(db_error)?
    .ok_or_else(|| ApiError::not_found(messages::resource_not_found(made.target.0)))?;
    Err(ApiError::CreatedBefore(Box::new(CreatedBefore {
        error: messages::CREATED_BEFORE.to_string(),
        id: made.target.0,
        // A record that is new was never saved, and its `modified` is its `created`.
        revision: Revision {
            number: 0,
            modified: Some(row.created),
        }
        .to_string(),
    })))
}

/// The SHA-256 of what was sent. A multipart body has a new boundary each time, so its parts count
/// and not its bytes.
fn hash(resource: &str, body: &RequestBody) -> Result<String, ApiError> {
    let mut hash = Sha256::new();
    let mut part = |bytes: &[u8]| {
        hash.update((bytes.len() as u64).to_be_bytes());
        hash.update(bytes);
    };
    part(resource.as_bytes());
    part(&serde_json::to_vec(body.payload.object()).map_err(ApiError::internal)?);
    for (index, file) in body.uploads.files.iter() {
        part(index.to_string().as_bytes());
        part(file.name.as_bytes());
        part(&file.bytes);
    }
    Ok(format!("{:x}", hash.finalize()))
}
